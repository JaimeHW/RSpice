//! Running a digital process function.
//!
//! [`cfg_eval`](super::cfg_eval) is the reference interpreter for the analog
//! body: it walks a [`CfgFunction`] to completion and hands back every value it
//! computed. A process function cannot be evaluated that way, because it does
//! not run to completion — it suspends, and the simulation kernel decides
//! when it resumes.
//!
//! So this is a second interpreter, and the difference between the two is the
//! whole of its design. It walks the same graph over a different value domain
//! (four-state, not `f64`), and instead of returning a value table it returns
//! *what happened*: the process finished, or it suspended on something, and if
//! it suspended, everything needed to start it again.
//!
//! # What the caller supplies
//!
//! Two things, kept apart because they have different lifetimes:
//!
//! - the [`CanonicalDigitalPlan`], which is compiled data — signal widths, the
//!   process functions themselves — and never changes while a simulation runs;
//! - a [`DigitalEnvironment`], which is the live signal store and the sink for
//!   deferred updates, and changes constantly.
//!
//! The interpreter owns neither. It owns no clock either: a `#delay` reports
//! the number of design ticks it wants in [`DigitalWaitRequest::Delay`] and stops
//! there, because the interpreter has no basis for an opinion about when that
//! is. Time is the kernel's.
//!
//! # The execution contract
//!
//! Stated in [`digital`](super::digital)'s module documentation, which is the
//! specification this implements. Restated here only where honouring it
//! required a decision the contract did not make:
//!
//! - **A `Wait` resumes as a `Jump`.** So the value table does *not* survive a
//!   suspension: [`resume`] starts with an empty table and binds only the
//!   resume block's parameters from the [`DigitalResumeState`]. Anything a
//!   process needs across a suspension travels in those parameters, which is
//!   exactly what the contract says, and starting from an empty table is how
//!   this interpreter proves the lowering got it right rather than accidentally
//!   papering over a missing block argument.
//! - **An unavailable analog variable suspends at its read.** An implicit
//!   same-time barrier captures only values live at that instruction. Resuming
//!   restores those values and retries the read, preserving earlier operands
//!   and effects even when the read occurs inside a conditional expression.
//! - **Section 5.2.1 resizing happens at the write**, in [`apply_write`], and
//!   nowhere else. The lowering emits no resize node — a right-hand side
//!   arrives at its natural width and the target's declared width is applied
//!   here. This is assignment-context resizing, which zero-fills; it is not the
//!   literal padding rule of section 3.5.1, where a leading `x` extends with
//!   itself.
//! - **A branch on an ambiguous condition takes the false path**, IEEE
//!   1364-2005 section 9.4: a condition that is `x` or `z` "shall not be
//!   executed" as true, and the `else` runs if there is one. The lowering has
//!   already reduced a wide condition to one bit, but [`truth`] is applied
//!   regardless so a width-one `x` and a wide `x` reach the same answer.
//!
//! # What is not here
//!
//! Region ordering, time-slot iteration, and the decision to resume a process
//! at all. Those need every process at once and belong to the kernel; this
//! interpreter runs exactly one process for exactly as long as it will run,
//! then reports. [`classify_edge`] and [`term_is_satisfied`] are provided
//! because the classification is a semantic rule of the same standard rather
//! than a scheduling policy — the kernel decides *which* signals changed, and
//! these decide whether such a change means anything to a given process.

use std::{borrow::Cow, collections::HashMap, sync::Arc};

use super::cfg::{
    CfgFunction, CfgTerminator, CfgValueKind, CfgValueType, DigitalDisableTarget, DigitalWait,
    is_leaf_kind,
};
use super::digital::{
    CanonicalDigitalPlan, CfgDigitalProcess, DigitalDriverId, DigitalEdge, DigitalEventExpression,
    DigitalOverrideId, DigitalRoutineId, DigitalSchedulingRegion, DigitalScopeId,
    DigitalSensitivityTerm, DigitalSignal, DigitalSystemCallId, DigitalWriteSelect,
    DigitalWriteTarget,
};
use super::digital_value::{self, FourStateValue, truth};
use super::ids::{BlockId, DigitalAnalogProbeId, DigitalProcessId, DigitalSignalId, ValueId};
use crate::four_state::FourStateBit;

#[path = "digital_eval_analog_samples.rs"]
mod analog_samples;
use analog_samples::AnalogReadPlan;
#[path = "digital_eval_checkpoint.rs"]
pub mod checkpoint;

// ============================================================================
// The environment
// ============================================================================

/// The live half of a running digital simulation, as the interpreter sees it.
///
/// Deliberately small, and deliberately free of anything structural. Widths,
/// bounds, and process bodies come from the [`CanonicalDigitalPlan`], which the
/// interpreter reads directly; an environment that also had to answer "how wide
/// is this signal" would be a second authority on a question the compiler has
/// already settled, and the two could disagree.
///
/// Every signal a plan declares must be readable. An environment that returns
/// `None` from [`read_signal`](Self::read_signal) is reporting a store that was
/// not built from this plan, and the interpreter refuses rather than inventing
/// a value.
///
/// # What an implementation owes the kernel
///
/// [`write_signal`](Self::write_signal) is the only notification a blocking
/// write produces. An event kernel that must wake other processes on a change
/// observes it there, by comparing against what the store already held — the
/// interpreter does not report the old value, because a store that cannot see
/// its own previous contents cannot implement the trait usefully anyway.
pub trait DigitalEnvironment {
    /// Reporting tick and physical time of this activation. The containing plan
    /// supplies tick precision and the process supplies its module's time unit.
    /// A host must set this before starting or resuming a process.
    fn read_clock(&self) -> Option<DigitalClock>;

    /// The signal's value right now, at its declared width.
    ///
    /// Called once per [`CfgValueKind::DigitalSignalRead`] node, at the moment
    /// that node runs. Two reads of one signal on either side of a suspension
    /// are two calls and may return different values; that is the point of the
    /// node not being common-subexpressioned.
    fn read_signal(&self, signal: DigitalSignalId) -> Option<FourStateValue>;

    /// Replace the signal's whole value.
    ///
    /// Whole, not a slice: bit and part selects are resolved into a
    /// read-modify-write by [`apply_write`] before reaching here, so an
    /// implementation stores what it is given and nothing more. The value is
    /// always the signal's declared width.
    fn write_signal(&mut self, signal: DigitalSignalId, value: FourStateValue);

    /// Accept a nonblocking update for a later scheduling region.
    ///
    /// The right-hand side has already been evaluated and resized — the update
    /// carries a value, not an expression, which is what makes `a <= b; b <= a;`
    /// a swap. The target and region ride along so the kernel can apply it with
    /// [`apply_deferred`] when the region it names drains. A positive delay is
    /// relative to this activation. An event wait registers at this statement
    /// and observes subsequent changes; the process continues in either case.
    /// Once satisfied, the update joins the named region. Zero stays in this slot.
    fn defer_update(&mut self, update: DigitalDeferredUpdate);

    /// Replace a real variable's whole value.
    ///
    /// The real twin of [`write_signal`](Self::write_signal), and deliberately
    /// not [`drive_real_signal`](Self::drive_real_signal): a procedural write
    /// is IEEE 1364-2005 section 6.2's write of a *variable*, which has no
    /// drivers and therefore no resolution. Routing one through the driver
    /// table would give it a contribution slot to be folded against, and a
    /// `wrealsum` variable is not a thing the language has.
    ///
    /// No select rides along, for the reason [`DigitalRealDrive`] carries none:
    /// a real has no bits, so a partial write of one does not exist.
    fn write_real_signal(&mut self, signal: DigitalSignalId, value: f64);

    /// The real net's value right now (Verilog-AMS LRM 2.4 section 3.7).
    ///
    /// A second method rather than a widened return type on
    /// [`read_signal`](Self::read_signal), because the caller always knows
    /// which it wants: the node it is evaluating is either a
    /// `DigitalSignalRead` or a `DigitalRealSignalRead`, and the plan settled
    /// which at compile time. A union return would make every four-state
    /// consumer unwrap a case the compiler already ruled out.
    fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64>;

    /// The continuous-domain potential this probe names, right now.
    ///
    /// Verilog-AMS LRM 2.4 section 7.3.3 makes the read legal; section 7.3.6.3
    /// says which value it is — "the analog value calculated for the time
    /// corresponding to a real promotion of the digital time at which the
    /// expression is evaluated". Choosing that value is the environment's
    /// whole job here, because only the environment knows what the analog
    /// solver has settled: the interpreter has no clock, no solution vector,
    /// and no way to interpolate one.
    ///
    /// `None` is a probe the environment was not built for, and the
    /// interpreter refuses rather than reading zero volts — a missing node is
    /// not a grounded one.
    ///
    /// A default implementation returning `None` is deliberately *not*
    /// provided. An environment that silently answered "no such probe" for
    /// every probe would turn a wiring mistake into a refusal at simulation
    /// time on a design that compiled, which is exactly the shape of failure
    /// the plan's probe table exists to make impossible.
    fn read_analog_potential(&self, probe: DigitalAnalogProbeId) -> Option<f64>;

    /// A connect module's driver access function (Verilog-AMS LRM 2.4 section
    /// 9.22) over the drivers of the net `port` joins: the count, or driver
    /// `index`'s state, strength or type, at the query's
    /// [`bit_width`](super::digital::DigitalDriverQuery::bit_width). `index`
    /// is `None` when the call's index is `x`, `z`, a negative literal
    /// `integer` value or real.
    ///
    /// An error is a question the host cannot answer, such as an index past
    /// the last driver, and the interpreter refuses with it rather than
    /// answering a value no driver has.
    fn driver_query(
        &self,
        _port: DigitalSignalId,
        query: super::digital::DigitalDriverQuery,
        _index: Option<u64>,
    ) -> Result<FourStateValue, String> {
        Err(format!(
            "{} needs the drivers of the net its connect module's port joins, and this host \
             keeps no driver table",
            query.name()
        ))
    }

    /// Sample the current supplied by the analog solver for this flow probe.
    /// Environments without current bindings explicitly report unavailable.
    fn read_analog_flow(&self, _probe: DigitalAnalogProbeId) -> Option<f64> {
        None
    }

    /// The value published by the normal analog evaluation, without replay.
    /// None requests a same-time sampling barrier. The kernel supplies a fresh
    /// sample before resuming the resulting `AnalogSample` continuation.
    fn read_analog_variable(&self, _probe: DigitalAnalogProbeId) -> Option<f64> {
        None
    }

    /// The values of the drivers of the net being resolved, for a real
    /// nettype's resolution function (IEEE 1800-2017 section 6.6.7).
    ///
    /// Only a host that is resolving a net has any, which is why the default
    /// is empty rather than absent: outside a resolution the array has no
    /// entries, so `drivers.size()` answers zero and every `drivers[i]` is
    /// out of range. A resolution function cannot be called from anywhere
    /// else — nothing in a process reaches one — so the empty default is a
    /// statement about hosts, not a value any design can observe.
    fn resolution_drivers(&self) -> &[f64] {
        &[]
    }

    /// Accept one driver's contribution to a real net.
    ///
    /// The real twin of [`drive_signal`](Self::drive_signal), and it carries no
    /// select: section 3.7 makes a `wreal` a real-valued connection with no
    /// bits, so there is no partial drive of one to represent.
    ///
    /// How several contributions combine is the kernel's, exactly as IEEE
    /// 1364-2005 table 4-1 is for a `wire`. The net's declaration says *which*
    /// rule — the compiler's half — and the store applies it.
    fn drive_real_signal(&mut self, drive: DigitalRealDrive);

    /// Accept one driver's contribution to a net.
    ///
    /// Deliberately *not* [`write_signal`](Self::write_signal), and deliberately
    /// without a default implementation that forwards to it. A net with two
    /// drivers has one value per driver and a resolution between them (IEEE
    /// 1364-2005 section 7.9); an implementation that stored a drive into the
    /// net would resolve it by last-write-wins, which is the exact bug the
    /// driver identity exists to prevent, and it would do so silently. An
    /// implementation that has no resolver yet should store the contribution
    /// per driver and resolve a single-driver net as that driver's value —
    /// which is correct, and stays correct when the resolver arrives.
    ///
    /// The value is already resized to the target's width per section 5.2.1.
    fn drive_signal(&mut self, drive: DigitalDrive);

    /// Perform a system task enable (IEEE 1364-2005 section 17).
    ///
    /// `args` are the site's evaluated operands, in the order its
    /// [`DigitalSystemArgument::Value`](super::digital::DigitalSystemArgument::Value)
    /// and in-out entries name them; the plan's site table describes the
    /// rest. The host decides what the task does — an environment that hosts
    /// no system tasks refuses rather than skipping one, because a skipped
    /// `$finish` is a run that does not end where its author said.
    fn system_task(
        &mut self,
        site: DigitalSystemCallId,
        _args: &[DigitalScalar],
    ) -> Result<DigitalTaskOutcome, DigitalEvalError> {
        Err(DigitalEvalError::SystemCallUnavailable {
            site,
            detail: "this environment hosts no system tasks".into(),
        })
    }

    /// Call a system function, returning its value and its outputs.
    fn system_function(
        &mut self,
        site: DigitalSystemCallId,
        _args: &[DigitalScalar],
    ) -> Result<DigitalFunctionOutcome, DigitalEvalError> {
        Err(DigitalEvalError::SystemCallUnavailable {
            site,
            detail: "this environment hosts no system functions".into(),
        })
    }

    /// Execute the procedural continuous assignment statement `site` (IEEE
    /// 1364-2005 section 9.3). The plan's entry says what it installs or
    /// removes; the environment evaluates an installed right-hand side through
    /// [`evaluate_override`] now and whenever an operand changes. An
    /// environment with no override store refuses rather than skipping one,
    /// because a skipped `force` is a design that runs on values its author
    /// overrode.
    fn procedural_override(&mut self, site: DigitalOverrideId) -> Result<(), DigitalEvalError> {
        Err(DigitalEvalError::OverrideUnavailable {
            site,
            detail: "this environment holds no procedural continuous assignments".into(),
        })
    }
}

/// Whether the calling thread continues after a system task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalTaskControl {
    Continue,
    /// `$finish`, `$stop` and `$fatal`: the thread ends here (IEEE 1364-2005
    /// section 17.4), and the interpreter reports
    /// [`DigitalProcessOutcome::Halted`].
    Halt,
}

/// What a system task produced.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalTaskOutcome {
    pub control: DigitalTaskControl,
    /// One value per output the site declares, written back by the lowering.
    pub outputs: Vec<DigitalScalar>,
}

impl DigitalTaskOutcome {
    pub const CONTINUE: Self = Self {
        control: DigitalTaskControl::Continue,
        outputs: Vec::new(),
    };
}

/// What a system function produced.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalFunctionOutcome {
    pub value: DigitalScalar,
    /// One value per output the site declares, written back by the lowering.
    pub outputs: Vec<DigitalScalar>,
}

/// Time belongs to an activation, including its zero-delay consequences.
/// An analog crossing may have a reporting tick on either side of its physical
/// time; this does not authorize consuming unrelated events at that tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DigitalClock {
    pub tick: u64,
    pub absolute_seconds: f64,
}

/// One driver's contribution to a net, evaluated.
///
/// The counterpart of [`DigitalDeferredUpdate`] for a continuous driver. It
/// carries both identities because they answer different questions: the driver
/// id says *whose* contribution this is, and the target says *which bits of the
/// net* it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigitalDrive {
    pub driver: DigitalDriverId,
    pub target: DigitalWriteTarget,
    /// Already resized to the target's width, per IEEE 1364-2005 section 5.2.1.
    /// A gated driver's (`DigitalStrengthPlan::gates`) carries its enable one
    /// bit above that width.
    pub value: FourStateValue,
}

/// One driver's contribution to a real net, evaluated.
///
/// No target and no width: a `wreal` has no bits, so a driver of one drives all
/// of it or none of it, and the driver identity is the whole of what the
/// resolution needs to tell two contributions apart.
///
/// `PartialEq` and not `Eq`, because an `f64` is not `Eq` — and the missing
/// reflexivity is a real property of the value rather than an inconvenience:
/// resolution and change detection both compare these, and a NaN that compared
/// equal to itself would be lying about which of the two it is.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalRealDrive {
    pub driver: DigitalDriverId,
    pub value: f64,
}

/// A nonblocking write, evaluated but not yet applied.
///
/// `PartialEq` and not `Eq` since [`DigitalUpdate::Real`] arrived, for the
/// reason [`DigitalRealDrive`] gives: an `f64` is not `Eq`.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalDeferredUpdate {
    pub target: DigitalWriteTarget,
    /// The right-hand side, evaluated.
    pub value: DigitalUpdate,
    pub region: DigitalSchedulingRegion,
    /// Optional delay or event subscription captured with the RHS. The host
    /// delivers the update in its region only after this condition is satisfied.
    pub wait: Option<DigitalWaitRequest>,
}

/// The value half of a deferred update.
///
/// Two cases because the two domains defer differently in one respect that
/// matters: a four-state update was resized to the target's width when the
/// process ran (IEEE 1364-2005 section 5.2.1 makes the width a property of the
/// assignment, and by the time the update lands the statement is over), and a
/// real update has no width to have been resized to.
///
/// The alternative — one `FourStateValue` field and a real tunnelled through
/// its bits — would put a `$realtobits` in the nonblocking queue that the
/// author did not write, and section 3.7 is explicit that the conversion is a
/// call rather than a coincidence of storage.
#[derive(Debug, Clone, PartialEq)]
pub enum DigitalUpdate {
    /// Already resized to the target's width per section 5.2.1.
    FourState(FourStateValue),
    /// A real variable's next value. No width, no select.
    Real(f64),
}

// ============================================================================
// Values
// ============================================================================

/// A value a process function computes.
///
/// Four cases and no more, because a process function's type system has four:
/// [`CfgValueType::FourState`](super::cfg::CfgValueType::FourState),
/// [`Integer`](super::cfg::CfgValueType::Integer),
/// [`Real`](super::cfg::CfgValueType::Real) — which Verilog-AMS LRM 2.4 section
/// 3.7's real net brought into the discrete domain — and
/// [`Effect`](super::cfg::CfgValueType::Effect). The last is not data — it is a
/// write's position in the instruction stream — so reading one is an error
/// rather than a value.
///
/// `Eq` is gone with the arrival of [`Self::Real`], and deliberately not
/// worked around: an `f64` is not `Eq`, and every comparison this type is used
/// in — a resume state against a recompiled function, one drive against the
/// last — wants IEEE 754's answer rather than a bit pattern's.
#[derive(Debug, Clone, PartialEq)]
pub enum DigitalScalar {
    FourState(FourStateValue),
    Integer(i32),
    /// A real, as a `wreal` net or a process-local `real` holds one.
    Real(f64),
    /// A write's ordering token. Carries no data and may not be read.
    Effect,
}

// ============================================================================
// Outcomes
// ============================================================================

/// What running a process produced.
#[derive(Debug, Clone, PartialEq)]
pub enum DigitalProcessOutcome {
    /// The process reached a timing control or an unavailable analog-variable read.
    Suspended(DigitalSuspension),
    /// The process reached a [`CfgTerminator::Return`] and is over.
    ///
    /// Only an `initial` process can produce this: IEEE 1364-2005 section 9.9.2
    /// makes an `always` process restart, and the lowering spells that as a back
    /// edge, so its function has no `Return` to reach. The interpreter does not
    /// consult [`CfgDigitalProcess::kind`] to decide — the graph decides, which
    /// is what makes the kind a description of the graph rather than a flag the
    /// runtime has to agree with.
    Finished,
    /// A system task at this site ended the thread (`$finish`, `$stop`,
    /// `$fatal`). Any process kind can halt; it never runs again.
    Halted(DigitalSystemCallId),
    /// The thread reached `fork` (IEEE 1364-2005 section 9.8.2) and waits at
    /// the join for the children it starts.
    Forked(DigitalFork),
    /// The thread reached `disable` (section 10.3). The kernel ends every
    /// execution of the target, this thread's included, and then runs the
    /// thread on from its state without yielding.
    Disabling(DigitalDisable),
}

/// A thread that reached `disable`: what it names, and the state the thread
/// goes on in. That state is unwound like any other thread's.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalDisable {
    target: DigitalDisableTarget,
    resume: DigitalResumeState,
}

impl DigitalDisable {
    pub fn target(&self) -> DigitalDisableTarget {
        self.target
    }

    pub fn resume_state(&self) -> &DigitalResumeState {
        &self.resume
    }

    pub fn into_parts(self) -> (DigitalDisableTarget, DigitalResumeState) {
        (self.target, self.resume)
    }
}

/// Where a thread goes when a `disable` reaches it (section 10.3, design P2
/// §4.1).
#[derive(Debug, Clone, PartialEq)]
pub enum DigitalUnwind {
    /// The thread is not inside the target.
    Untouched,
    /// The thread goes on from this state: where it stood inside the named
    /// block, leaving it at once, or at the enable of the disabled task,
    /// copying nothing back.
    Resume(DigitalResumeState),
    /// The thread's own code is inside the target, so the thread ends: a
    /// child forked inside the disabled task.
    End,
}

/// A thread that reached `fork`: one start state per branch, in source order,
/// and the state the thread resumes in once every branch has ended.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalFork {
    branches: Vec<DigitalResumeState>,
    join: DigitalResumeState,
}

impl DigitalFork {
    pub fn branches(&self) -> &[DigitalResumeState] {
        &self.branches
    }

    pub fn join(&self) -> &DigitalResumeState {
        &self.join
    }

    pub fn into_parts(self) -> (Vec<DigitalResumeState>, DigitalResumeState) {
        (self.branches, self.join)
    }
}

/// A suspended process: what it is waiting for, and how to start it again.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalSuspension {
    wait: DigitalWaitRequest,
    resume: DigitalResumeState,
}

impl DigitalSuspension {
    pub fn wait(&self) -> &DigitalWaitRequest {
        &self.wait
    }

    pub fn resume_state(&self) -> &DigitalResumeState {
        &self.resume
    }

    pub fn into_parts(self) -> (DigitalWaitRequest, DigitalResumeState) {
        (self.wait, self.resume)
    }
}

/// What a suspended process is waiting for, with its operands evaluated.
///
/// The counterpart of [`DigitalWait`], which is the compiled form. The
/// difference is the delay: the IR carries a [`ValueId`] because the operand is
/// evaluated when the wait is *reached*, and by the time a kernel sees this the
/// evaluation has happened.
#[derive(Debug, Clone, PartialEq)]
pub enum DigitalWaitRequest {
    /// Supply a current analog-owned variable sample, then resume at the read.
    /// This is a same-time evaluation barrier, not an HDL scheduling region.
    AnalogSample(DigitalAnalogProbeId),
    /// Repeat an event subscription without resuming on intermediate events.
    Repeated {
        count: super::digital_value::DigitalEventCount,
        event: Box<DigitalWaitRequest>,
    },
    /// `@(...)`: resume when one of these terms is satisfied.
    Event(Vec<DigitalSensitivityTerm>),
    /// Captured expression baselines, to observe after each dependent input change.
    Expressions(DigitalExpressionWait),
    /// Resume after this many ticks of the plan's resolved design precision,
    /// counted from suspension. Module-local delay rounding is already applied.
    Delay(i64),
}

#[derive(Debug, Clone, PartialEq)]
struct DigitalEventProgram {
    root: ValueId,
    instructions: Vec<ValueId>,
    dependencies: Vec<DigitalSignalId>,
}

#[derive(Debug, Clone, PartialEq)]
struct DigitalExpressionState {
    program: Arc<DigitalEventProgram>,
    edge: Option<DigitalEdge>,
    previous: DigitalScalar,
    assignment: Option<super::digital::DigitalAssignmentEventSelection>,
}

/// An event expression's live baselines. Prepared instruction graphs are shared
/// between activations; the baselines alone belong to a subscription/checkpoint.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalExpressionWait {
    plan_identity: [u8; 32],
    process: DigitalProcessId,
    /// The routine whose function holds the expressions, if not the process.
    routine: Option<DigitalRoutineId>,
    states: Vec<DigitalExpressionState>,
    dependencies: Vec<DigitalSignalId>,
}

impl DigitalExpressionWait {
    pub fn process(&self) -> DigitalProcessId {
        self.process
    }
    pub fn dependencies(&self) -> &[DigitalSignalId] {
        &self.dependencies
    }

    /// Observe one changed input at the instant its value is stored. The host
    /// must preserve intermediate changes. True reports one occurrence; all
    /// dependent baselines are refreshed even when an earlier term matched.
    /// This never executes the source process or its writes.
    pub fn observe<E: DigitalEnvironment + ?Sized>(
        &mut self,
        plan: &CanonicalDigitalPlan,
        changed: DigitalSignalId,
        environment: &mut E,
        scratch: &mut DigitalEvalScratch,
    ) -> Result<bool, DigitalEvalError> {
        if self.plan_identity != plan.content_identity {
            return Err(DigitalEvalError::ResumePlanMismatch);
        }
        let process = plan
            .process(self.process)
            .ok_or(DigitalEvalError::ProcessNotInPlan(self.process))?;
        let function = match self.routine {
            Some(routine) => {
                &plan
                    .routine(routine)
                    .ok_or(DigitalEvalError::InvalidRoutineCall {
                        routine,
                        detail: "the plan does not declare it",
                    })?
                    .function
            }
            None => &process.function,
        };
        let mut occurred = false;
        for state in &mut self.states {
            let assignment_change = state.assignment.is_some_and(|selection| {
                selection
                    .array
                    .cell_range()
                    .is_some_and(|range| range.contains(&changed.index()))
            });
            if !assignment_change && state.program.dependencies.binary_search(&changed).is_err() {
                continue;
            }
            let mut interpreter =
                Interpreter::with_function(plan, process, function, environment, scratch);
            interpreter.routine = self.routine;
            for id in &state.program.instructions {
                let value = interpreter.compute(*id)?;
                interpreter.scratch.table.define(*id, value);
            }
            if let Some(selection) = state.assignment {
                occurred |= interpreter
                    .selection_index(state.program.root, selection.signed)?
                    .and_then(|index| selection.array.element(index))
                    == Some(changed);
                continue;
            }
            let next = interpreter.scalar(state.program.root)?.into_owned();
            let satisfied = match (&state.previous, &next, state.edge) {
                (
                    DigitalScalar::FourState(previous),
                    DigitalScalar::FourState(next),
                    Some(edge),
                ) => classify_edge(previous.bit(0), next.bit(0)) == Some(edge),
                (_, _, None) => state.previous != next,
                _ => {
                    return Err(DigitalEvalError::InvalidEventExpression {
                        value: state.program.root,
                        detail: "edge event expression must have a bit-valued result".into(),
                    });
                }
            };
            state.previous = next;
            occurred |= satisfied;
        }
        Ok(occurred)
    }
}

/// Everything needed to start a suspended process again.
///
/// Opaque on purpose. A kernel stores one of these and hands it back to
/// [`resume`]; it cannot build one, because a state that named the wrong block
/// or carried the wrong number of arguments would be a silently wrong
/// resumption rather than a refused one. [`resume`] validates what it is given
/// anyway — a state can outlive a recompilation.
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalResumeState {
    plan_identity: [u8; 32],
    process: DigitalProcessId,
    block: BlockId,
    /// An implicit analog read resumes within the block. Ordinary timing
    /// controls enter the block and bind its parameters instead.
    analog_instruction: Option<usize>,
    arguments: Vec<DigitalScalar>,
    /// The routine the suspended frame runs; `None` for the process's own
    /// function.
    routine: Option<DigitalRoutineId>,
    /// That frame's automatic slots; empty outside an automatic routine.
    slots: Vec<DigitalScalar>,
    /// The task-enable frames below it, outermost first.
    callers: Vec<DigitalCallerFrame>,
    /// The disabled named block this thread leaves when it resumes, through
    /// the block's [`CfgValueKind::DigitalUnwinding`] test. Set only by
    /// [`Self::unwind`], for a thread the kernel runs again in the same time
    /// step.
    unwinding: Option<DigitalScopeId>,
}

/// A frame suspended at a task enable, waiting for the task to end
/// (IEEE 1364-2005 section 10.2.2).
#[derive(Debug, Clone, PartialEq)]
pub struct DigitalCallerFrame {
    /// The routine the frame runs; `None` for the process's own function.
    pub(crate) routine: Option<DigitalRoutineId>,
    /// The block the enable resumes into when the task ends.
    pub(crate) ret: BlockId,
    /// The frame's live values, bound to `ret`'s parameters.
    pub(crate) arguments: Vec<DigitalScalar>,
    /// The frame's automatic slots.
    pub(crate) slots: Vec<DigitalScalar>,
}

impl DigitalResumeState {
    /// The routine the suspended frame runs, if it is not the process's own.
    pub fn routine(&self) -> Option<DigitalRoutineId> {
        self.routine
    }

    /// The suspended frame's automatic slots.
    pub fn slots(&self) -> &[DigitalScalar] {
        &self.slots
    }

    /// The task-enable frames below the suspended one, outermost first.
    pub fn callers(&self) -> &[DigitalCallerFrame] {
        &self.callers
    }

    /// The process this state belongs to.
    pub fn process(&self) -> DigitalProcessId {
        self.process
    }

    /// The block execution will re-enter.
    pub fn block(&self) -> BlockId {
        self.block
    }

    /// The instruction awaiting an analog sample, or None for a timing control.
    pub fn analog_instruction(&self) -> Option<usize> {
        self.analog_instruction
    }

    /// Captured values: block parameters for a timing control, or the live
    /// expression operands at an analog read barrier.
    pub fn arguments(&self) -> &[DigitalScalar] {
        &self.arguments
    }

    /// The disabled named block this state leaves when it resumes.
    pub fn unwinding(&self) -> Option<DigitalScopeId> {
        self.unwinding
    }

    /// Where this thread goes when `target` is disabled (IEEE 1364-2005
    /// section 10.3, design P2 §4.1). The outermost frame inside the target
    /// decides, and every frame above it is dropped: a task those frames
    /// were running copies nothing back.
    ///
    /// A frame is inside a named block when the block it resumes in tests
    /// for that block's unwinding, which every resume block inside a
    /// disabled block does; inside a task when it runs the task. `own` marks
    /// the disabling thread's state: a task that disables itself returns,
    /// copying its outputs back, so its running frame is left to do that.
    pub fn unwind(
        &self,
        plan: &CanonicalDigitalPlan,
        target: DigitalDisableTarget,
        own: bool,
    ) -> DigitalUnwind {
        let depth = self.callers.len();
        // Frames outermost first: the callers, then the running frame.
        let frame = |index: usize| match self.callers.get(index) {
            Some(caller) => (caller.routine, caller.ret),
            None => (self.routine, self.block),
        };
        let inside = |index: usize| {
            let (routine, block) = frame(index);
            match target {
                DigitalDisableTarget::Task(task) => routine == Some(task),
                // A read paused mid-block resumes past the block's tests.
                DigitalDisableTarget::Block(scope) => {
                    (index < depth || self.analog_instruction.is_none())
                        && self
                            .frame_function(plan, routine)
                            .is_some_and(|function| tests_unwinding(function, block, scope))
                }
            }
        };
        let Some(index) = (0..=depth).find(|index| inside(*index)) else {
            return DigitalUnwind::Untouched;
        };
        match target {
            DigitalDisableTarget::Block(scope) => {
                let mut state = self.at_frame(index);
                state.unwinding = Some(scope);
                DigitalUnwind::Resume(state)
            }
            DigitalDisableTarget::Task(_) if own && index == depth => DigitalUnwind::Untouched,
            DigitalDisableTarget::Task(_) if index == 0 => DigitalUnwind::End,
            DigitalDisableTarget::Task(_) => DigitalUnwind::Resume(self.at_frame(index - 1)),
        }
    }

    /// The function a frame running `routine` executes.
    fn frame_function<'p>(
        &self,
        plan: &'p CanonicalDigitalPlan,
        routine: Option<DigitalRoutineId>,
    ) -> Option<&'p CfgFunction> {
        match routine {
            Some(routine) => plan.routine(routine).map(|routine| &routine.function),
            None => plan.process(self.process).map(|process| &process.function),
        }
    }

    /// This state cut back to frame `index`, outermost first, which becomes
    /// the running frame and resumes where it waits.
    fn at_frame(&self, index: usize) -> DigitalResumeState {
        let Some(caller) = self.callers.get(index) else {
            return self.clone();
        };
        DigitalResumeState {
            plan_identity: self.plan_identity,
            process: self.process,
            block: caller.ret,
            analog_instruction: None,
            arguments: caller.arguments.clone(),
            routine: caller.routine,
            slots: caller.slots.clone(),
            callers: self.callers[..index].to_vec(),
            unwinding: None,
        }
    }
}

/// Whether `block` tests for the unwinding of `scope`.
fn tests_unwinding(function: &CfgFunction, block: BlockId, scope: DigitalScopeId) -> bool {
    function
        .blocks
        .get(usize::from(block))
        .is_some_and(|block| {
            block.instructions.iter().any(|instruction| {
                matches!(
                    function.value(instruction.result).kind,
                    CfgValueKind::DigitalUnwinding { scope: tested } if tested == scope
                )
            })
        })
}

// ============================================================================
// Errors
// ============================================================================

/// Why a process could not be run.
///
/// Execution requires a validated, immutable digital plan. These errors report
/// unavailable values, incompatible resume states, and runtime limits without
/// aborting the simulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DigitalEvalError {
    /// A sample-barrier continuation does not identify an analog-variable read.
    InvalidAnalogResume {
        block: BlockId,
        instruction: usize,
    },
    /// The host did not publish an activation clock, or its time is invalid.
    ClockUnavailable,
    /// A connect module's driver access function could not be answered: the
    /// host keeps no driver table for the port, or the index names no driver.
    DriverAccess {
        value: ValueId,
        detail: String,
    },
    InvalidClock,
    /// The caller paired a process with a different containing plan.
    ProcessNotInPlan(DigitalProcessId),
    /// A raw plan was supplied without a compiled content identity.
    UnsealedPlan,
    /// The state was produced by different compiled digital behavior.
    ResumePlanMismatch,
    /// A value was read before anything defined it.
    ///
    /// An unbound block parameter reaches here, which is how a resumption that
    /// lost an argument presents.
    UndefinedValue(ValueId),
    /// An analog-domain value appeared in a process function.
    AnalogValueInProcess(ValueId),
    /// A write's ordering token was read as data.
    EffectValueRead(ValueId),
    /// The plan does not declare a signal a node names.
    UndeclaredSignal(DigitalSignalId),
    /// Authored packed indices cannot be translated to the target's storage.
    InvalidWriteTarget(DigitalSignalId),
    /// A pure packed update has invalid width or selection metadata.
    InvalidPackedUpdate(ValueId),
    InvalidArrayShape(ValueId),
    /// The environment has no value for a declared signal.
    SignalUnavailable(DigitalSignalId),
    /// The plan does not declare an analog probe a node names.
    UndeclaredAnalogProbe(DigitalAnalogProbeId),
    /// The environment has no analog solution for a declared probe.
    ///
    /// Refused rather than read as zero volts, for the reason
    /// [`Self::SignalUnavailable`] is: an unbound net is not a grounded one,
    /// and a process that computed against a fabricated 0 V would produce a
    /// plausible waveform for a circuit nobody described.
    AnalogProbeUnavailable(DigitalAnalogProbeId),
    /// A block ended with [`CfgTerminator::Unset`].
    UnterminatedBlock(BlockId),
    /// A block's entry arguments do not match its parameter list.
    ArgumentArityMismatch {
        target: BlockId,
        expected: usize,
        found: usize,
    },
    /// The entry block of a process takes parameters, which nothing can bind.
    EntryBlockHasParameters(BlockId),
    /// A resume state built for a different process.
    ResumeProcessMismatch {
        expected: DigitalProcessId,
        found: DigitalProcessId,
    },
    /// A resume state naming a block this function does not have.
    ResumeBlockOutOfRange {
        block: BlockId,
        blocks: usize,
    },
    /// A `#delay` operand that is not an integer.
    NonIntegerDelay(ValueId),
    InvalidRepeatCount {
        value: ValueId,
        detail: String,
    },
    InvalidEventExpression {
        value: ValueId,
        detail: String,
    },
    /// Numeric conversion failed before the delay could be scheduled.
    InvalidDelay {
        value: ValueId,
        /// The delay as the process evaluated it, for the message.
        delay: String,
        detail: &'static str,
    },
    /// A typed numeric operator received a value from the wrong domain.
    /// Numeric conversions are explicit CFG nodes; this indicates malformed IR.
    MixedValueDomains(ValueId),
    InvalidNumericConversion {
        value: ValueId,
        detail: &'static str,
    },
    /// `$bitstoreal` was given a value with an `x` or a `z` in it.
    ///
    /// Neither standard rules on this case, so RSpice does, and it refuses.
    /// Verilog-AMS LRM 2.4 section 3.7 offers `$bitstoreal` as the conversion
    /// of a *bit pattern* into the real it encodes, and an unknown bit is the
    /// absence of a bit rather than a third value the IEEE 754 format has a
    /// place for. Substituting a `0` or a `1` would produce a specific, wrong,
    /// perfectly plausible number — the same reason
    /// [`FourStateValue::to_u64`](super::digital_value::FourStateValue::to_u64)
    /// answers `None` instead of guessing.
    ///
    /// A runtime refusal and not a compile-time one because the operand is a
    /// runtime value: a `reg` holds `x` until something writes it, and whether
    /// it still does when the conversion runs is a fact about the simulation.
    UnknownBitsToReal(ValueId),
    /// The process ran this many blocks without suspending or returning.
    StepLimitExceeded(usize),
    /// The run was stopped while the process ran without suspending.
    Aborted,
    /// The process stands where no path through its graph reaches a timing
    /// control, a return, or anything that could end the run: it loops in
    /// zero time forever (see [`super::digital_progress`]).
    LoopNeverWaits,
    /// The plan names a system call site it does not declare, or a call node
    /// disagrees with its site.
    InvalidSystemCall(ValueId),
    /// The environment cannot perform this system call.
    SystemCallUnavailable {
        site: DigitalSystemCallId,
        detail: String,
    },
    /// The system call ran and refused its arguments.
    SystemCallFailed {
        site: DigitalSystemCallId,
        detail: String,
    },
    /// The environment cannot carry out this procedural continuous
    /// assignment statement, or the plan does not declare it.
    OverrideUnavailable {
        site: DigitalOverrideId,
        detail: String,
    },
    /// Routine calls nested deeper than [`MAX_CALL_DEPTH`] (design P2 §4.1):
    /// an automatic routine recursing without end.
    CallDepth,
    /// A call names a routine the plan does not declare, or the call and the
    /// routine disagree.
    InvalidRoutineCall {
        routine: DigitalRoutineId,
        detail: &'static str,
    },
}

impl std::fmt::Display for DigitalEvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CallDepth => write!(
                f,
                "task and function calls nested deeper than {MAX_CALL_DEPTH}: an automatic \
                 routine recursed without end"
            ),
            Self::InvalidRoutineCall { routine, detail } => {
                write!(f, "call of {routine} is invalid: {detail}")
            }
            Self::InvalidAnalogResume { block, instruction } => write!(
                f,
                "analog sample continuation names invalid instruction {instruction} in block {block}"
            ),
            Self::ProcessNotInPlan(id) => write!(
                f,
                "process {id} is not a member of the supplied digital plan"
            ),
            Self::InvalidWriteTarget(signal) => {
                write!(f, "invalid packed write target for signal {signal}")
            }
            Self::InvalidPackedUpdate(value) => write!(f, "invalid packed update at value {value}"),
            Self::UnsealedPlan => write!(f, "digital plan has no compiled content identity"),
            Self::ClockUnavailable => write!(f, "digital process activation has no clock"),
            Self::DriverAccess { detail, .. } => write!(f, "{detail}"),
            Self::InvalidClock => write!(
                f,
                "digital process activation has an invalid clock or time scale"
            ),
            Self::ResumePlanMismatch => write!(
                f,
                "resume state belongs to a different compiled digital plan"
            ),
            Self::UndefinedValue(value) => {
                write!(
                    f,
                    "value {} was read before it was defined",
                    usize::from(*value)
                )
            }
            Self::AnalogValueInProcess(value) => write!(
                f,
                "value {} is an analog-domain value and cannot appear in a digital process",
                usize::from(*value)
            ),
            Self::EffectValueRead(value) => write!(
                f,
                "value {} is a write's ordering token and carries no readable data",
                usize::from(*value)
            ),
            Self::UndeclaredSignal(signal) => write!(
                f,
                "signal {} is not declared by this digital plan",
                usize::from(*signal)
            ),
            Self::SignalUnavailable(signal) => write!(
                f,
                "the environment has no value for signal {}",
                usize::from(*signal)
            ),
            Self::UndeclaredAnalogProbe(probe) => write!(
                f,
                "analog probe {} is not declared by this digital plan",
                usize::from(*probe)
            ),
            Self::AnalogProbeUnavailable(probe) => write!(
                f,
                "the environment has no analog solution for probe {}",
                usize::from(*probe)
            ),
            Self::UnterminatedBlock(block) => {
                write!(f, "block {} has no terminator", usize::from(*block))
            }
            Self::ArgumentArityMismatch {
                target,
                expected,
                found,
            } => write!(
                f,
                "block {} takes {expected} parameters but {found} arguments were passed",
                usize::from(*target)
            ),
            Self::EntryBlockHasParameters(block) => write!(
                f,
                "entry block {} takes parameters, which no caller can bind",
                usize::from(*block)
            ),
            Self::ResumeProcessMismatch { expected, found } => write!(
                f,
                "resume state belongs to process {} and cannot resume process {}",
                usize::from(*found),
                usize::from(*expected)
            ),
            Self::ResumeBlockOutOfRange { block, blocks } => write!(
                f,
                "resume state names block {} of a function with {blocks} blocks",
                usize::from(*block)
            ),
            Self::InvalidRepeatCount { value, detail } => {
                write!(f, "invalid repeat count {value:?}: {detail}")
            }
            Self::InvalidArrayShape(value) => {
                write!(f, "invalid array shape at value {}", usize::from(*value))
            }
            Self::InvalidEventExpression { value, detail } => {
                write!(f, "event expression {}: {detail}", usize::from(*value))
            }
            Self::InvalidDelay { delay, detail, .. } => write!(f, "delay {delay}: {detail}"),
            Self::NonIntegerDelay(value) => write!(
                f,
                "value {} is a delay operand but is not an integer",
                usize::from(*value)
            ),
            Self::MixedValueDomains(value) => write!(
                f,
                "value {} has the wrong numeric domain for its CFG operator",
                usize::from(*value)
            ),
            Self::InvalidNumericConversion { value, detail } => write!(
                f,
                "numeric conversion at value {} failed: {detail}",
                usize::from(*value)
            ),
            Self::UnknownBitsToReal(value) => write!(
                f,
                "value {} reached `$bitstoreal` with an `x` or `z` bit; the conversion is \
                 defined over an IEEE 754 bit pattern and an unknown bit is not one, so there \
                 is no real to produce — drive every bit of the operand before converting it",
                usize::from(*value)
            ),
            Self::StepLimitExceeded(limit) => write!(
                f,
                "the process entered {limit} blocks without suspending or returning"
            ),
            Self::Aborted => f.write_str("the run was stopped while the process was running"),
            Self::LoopNeverWaits => f.write_str(
                "it is in a loop with no timing control and no way out on any path, so it \
                 runs forever without letting simulation time advance",
            ),
            Self::InvalidSystemCall(value) => write!(
                f,
                "value {} names a system call the plan does not declare consistently",
                usize::from(*value)
            ),
            Self::SystemCallUnavailable { site, detail } => {
                write!(f, "system call {site} cannot run here: {detail}")
            }
            Self::SystemCallFailed { site, detail } => write!(f, "system call {site}: {detail}"),
            Self::OverrideUnavailable { site, detail } => write!(f, "{site}: {detail}"),
        }
    }
}

impl std::error::Error for DigitalEvalError {}

/// Blocks one activation runs between two polls of the run's abort hook
/// ([`rspice_veriloga_runtime::loop_abort`]).
///
/// IEEE 1364-2005 section 9.9.2 calls a loop that never lets time advance a
/// hang, but a long loop that ends is a legal program, and no count tells the
/// two apart: the most any ivtest needs is under 6 million blocks
/// (`pow_reg_signed`, one `initial` looping over every 16-bit base without
/// suspending). So a process runs as long as it runs. A loop with no way out
/// is refused as soon as the graph shows it
/// ([`DigitalEvalError::LoopNeverWaits`]); any other is ended by the run's
/// Stop or time limit, polled at this interval.
const ABORT_POLL_INTERVAL: usize = rspice_veriloga_runtime::loop_abort::POLL_INTERVAL as usize;

/// Blocks one activation runs between asking whether the thread can still
/// suspend at all ([`DigitalEvalError::LoopNeverWaits`]). A loop with no way
/// out is reported within this many blocks of entering it, a small fraction of
/// a second, instead of running until the run is stopped.
const PROGRESS_CHECK_INTERVAL: usize = 1 << 18;

/// The deepest a thread's task and function calls may nest (design P2 §4.1).
pub const MAX_CALL_DEPTH: usize = 100_000;

// ============================================================================
// Edge classification
// ============================================================================

/// Which edge, if any, a scalar transition is.
///
/// Rows are the previous bit, columns the new one, both in the truth tables'
/// `0 1 x z` order. Transcribed from IEEE 1364-2005 table 5-2: a `posedge` is a
/// transition *towards* 1 and a `negedge` one towards 0, where `x` and `z`
/// count as "away from" whichever of 0 and 1 the value used to be. So `0`→`x`
/// is a posedge and `1`→`x` is a negedge, while `x`→`z` is neither — nothing
/// about it moved towards either rail.
///
/// A table rather than a rule for the reason section 5.1's tables are tables:
/// it can be read against the document, and the alternative is a chain of
/// conditions nobody can check by eye.
pub const EDGE_TABLE: [[Option<DigitalEdge>; 4]; 4] = {
    const P: Option<DigitalEdge> = Some(DigitalEdge::Posedge);
    const N: Option<DigitalEdge> = Some(DigitalEdge::Negedge);
    const NONE: Option<DigitalEdge> = None;
    [
        //           0     1     x     z
        /* 0 */ [NONE, P, P, P],
        /* 1 */ [N, NONE, N, N],
        /* x */ [N, P, NONE, NONE],
        /* z */ [N, P, NONE, NONE],
    ]
};

/// Where a bit sits in [`EDGE_TABLE`].
///
/// The same order [`digital_value::TABLE_ORDER`] uses, and
/// [`tests::the_edge_table_is_indexed_like_the_truth_tables`] pins that it stays
/// so: a reordering of [`FourStateBit`] that permuted one set of tables and not
/// the other would be very hard to see.
const fn edge_index(bit: FourStateBit) -> usize {
    match bit {
        FourStateBit::Zero => 0,
        FourStateBit::One => 1,
        FourStateBit::Unknown => 2,
        FourStateBit::HighImpedance => 3,
    }
}

/// Classify a scalar transition, IEEE 1364-2005 table 5-2.
pub const fn classify_edge(previous: FourStateBit, next: FourStateBit) -> Option<DigitalEdge> {
    EDGE_TABLE[edge_index(previous)][edge_index(next)]
}

/// Whether a change of one signal satisfies one sensitivity term.
///
/// The caller has already established that the term names the signal that
/// changed; this decides whether the change is the kind the term asked for.
///
/// - An edge-qualified term looks at the least significant bit only, per IEEE
///   1364-2005 section 9.7.2: an edge on a vector is an edge on its LSB.
/// - A level-sensitive term fires on any change of value, and on nothing else —
///   a write that stores what the signal already held is not an event, which is
///   what keeps a combinational `@*` process from re-triggering itself forever.
pub fn term_is_satisfied(
    term: &DigitalSensitivityTerm,
    previous: &FourStateValue,
    next: &FourStateValue,
) -> bool {
    match term.edge {
        Some(edge) => classify_edge(previous.bit(0), next.bit(0)) == Some(edge),
        None => previous != next,
    }
}

/// Whether a change of one real net satisfies one sensitivity term.
///
/// The real counterpart of [`term_is_satisfied`], and it answers a shorter
/// question because the standard asks a shorter one. Verilog-AMS LRM 2.4
/// section 3.7 gives a `wreal` a value and no bits; the event a `@(net)` term
/// waits for is that value changing, and there is no edge to classify — the
/// front end refuses `posedge` on a real rather than inventing a threshold, so
/// an edge-qualified term here is a disagreement and is reported as
/// unsatisfied rather than guessed at.
///
/// **Exact inequality, with no tolerance.** The event is a change of value, not
/// a change large enough to matter: a model that ramps by 1e-18 per step has
/// changed, and an epsilon here would silently stop waking the processes that
/// said they wanted to know. Which also means a NaN never wakes anything by
/// staying NaN, and always wakes on the transition into or out of one, both of
/// which are what `!=` says.
pub fn real_term_is_satisfied(term: &DigitalSensitivityTerm, previous: f64, next: f64) -> bool {
    term.edge.is_none() && previous != next
}

/// Whether a change of one real net satisfies any term of a sensitivity list.
pub fn any_real_term_is_satisfied(
    terms: &[DigitalSensitivityTerm],
    signal: DigitalSignalId,
    previous: f64,
    next: f64,
) -> bool {
    terms
        .iter()
        .filter(|term| term.signal == signal)
        .any(|term| real_term_is_satisfied(term, previous, next))
}

/// Whether a change of `signal` satisfies any term of a sensitivity list.
pub fn any_term_is_satisfied(
    terms: &[DigitalSensitivityTerm],
    signal: DigitalSignalId,
    previous: &FourStateValue,
    next: &FourStateValue,
) -> bool {
    terms
        .iter()
        .filter(|term| term.signal == signal)
        .any(|term| term_is_satisfied(term, previous, next))
}

// ============================================================================
// Writes
// ============================================================================

/// The width one write drives.
///
/// Not the signal's width unless the target is the whole signal: assigning to
/// `q[3]` resizes the right-hand side to one bit, not to `q`'s.
fn target_width(
    signal: &DigitalSignal,
    select: &DigitalWriteSelect,
) -> Result<u32, DigitalEvalError> {
    select
        .checked_width(signal.declared_range())
        .ok_or(DigitalEvalError::InvalidWriteTarget(signal.id))
}

/// Perform one write against the environment, resizing per section 5.2.1.
///
/// The single place assignment-context resizing happens. A bit or part select
/// is a read-modify-write of the whole signal, so the environment only ever
/// sees whole values; bits the select does not name keep what they held, and
/// bits the select names that lie outside the signal are dropped, which is IEEE
/// 1364-2005 section 5.2.1's rule for an out-of-range select on the left-hand
/// side. It is not symmetric with the read side, where an out-of-range select
/// yields `x` — reading a bit that does not exist has to produce *something*,
/// and writing one does not.
pub fn apply_write<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &mut E,
    target: &DigitalWriteTarget,
    value: &FourStateValue,
) -> Result<(), DigitalEvalError> {
    let signal = plan
        .signal(target.signal)
        .ok_or(DigitalEvalError::UndeclaredSignal(target.signal))?;
    if signal.kind.is_real() || !signal.procedurally_assignable {
        return Err(DigitalEvalError::InvalidWriteTarget(signal.id));
    }
    let width = target_width(signal, &target.select)?;
    let value = value.resized(width);

    let next = match &target.select {
        DigitalWriteSelect::Whole => value,
        // A declared index is a name, so where the write lands is
        // `DigitalWriteSelect::low_position`'s answer against the signal's own
        // declaration rather than the index itself.
        select => {
            let mut current = read_signal(environment, signal)?;
            patch(
                &mut current,
                select.low_position(signal.declared_range()),
                &value,
            );
            current
        }
    };
    environment.write_signal(target.signal, next);
    Ok(())
}

/// Apply a deferred nonblocking update.
///
/// What a kernel calls when the region an update named drains. The value was
/// resized when the process ran; the *target* is resolved now, against whatever
/// the signal holds at this moment, so two nonblocking writes to different bits
/// of one signal in one time slot both survive.
pub fn apply_deferred<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &mut E,
    update: &DigitalDeferredUpdate,
) -> Result<(), DigitalEvalError> {
    match &update.value {
        DigitalUpdate::FourState(value) => apply_write(plan, environment, &update.target, value),
        // A real variable is written whole, so there is no target to resolve
        // against what the signal holds now — the read-modify-write the
        // four-state path performs has no partial write to perform.
        DigitalUpdate::Real(value) => {
            let signal = plan
                .signal(update.target.signal)
                .ok_or(DigitalEvalError::UndeclaredSignal(update.target.signal))?;
            if !signal.kind.is_real()
                || !signal.procedurally_assignable
                || update.target.select != DigitalWriteSelect::Whole
            {
                return Err(DigitalEvalError::InvalidWriteTarget(signal.id));
            }
            environment.write_real_signal(signal.id, *value);
            Ok(())
        }
    }
}

/// Overwrite the bits of `current` starting at *position* `low`, counting from
/// the least significant end.
///
/// A position and not a declared index: the caller has already resolved the
/// select against the signal's declaration through
/// [`DigitalWriteSelect::low_position`], the same rule
/// [`digital_value::part_select`] reads back against. A position outside
/// `current` writes nothing, IEEE 1364-2005 section 5.2.1's rule for an
/// out-of-range left-hand side, and that is also how a declared index the
/// signal does not name comes to write nothing.
fn patch(current: &mut FourStateValue, low: i64, value: &FourStateValue) {
    for offset in 0..value.width() {
        let position = low.saturating_add(i64::from(offset));
        if position < 0 || position >= i64::from(current.width()) {
            continue;
        }
        current.set_bit(position as u32, value.bit(offset));
    }
}

fn read_signal<E: DigitalEnvironment + ?Sized>(
    environment: &E,
    signal: &DigitalSignal,
) -> Result<FourStateValue, DigitalEvalError> {
    let value = environment
        .read_signal(signal.id)
        .ok_or(DigitalEvalError::SignalUnavailable(signal.id))?;
    // Normalised rather than trusted. A store built from this plan already
    // holds the declared width; one that does not would otherwise make every
    // downstream width silently wrong, and section 5.2.1's rule is the right
    // answer to the question anyway.
    Ok(if value.width() == signal.width {
        value
    } else {
        value.resized(signal.width)
    })
}

// ============================================================================
// Running a process
// ============================================================================

/// One activation's SSA value table.
///
/// A slot holds whatever was last written to it, and a *generation stamp* says
/// which activation wrote it: the slot is defined now exactly when its stamp
/// equals [`current`](Self::current). Entering a function bumps the generation,
/// which empties the whole table in constant time.
///
/// That is the whole reason the table is not a `Vec<Option<DigitalScalar>>`
/// cleared at every entry. Clearing is O(|values|) per activation and drops
/// every value the previous activation left, one at a time; a gate-level
/// process runs about five instructions per activation over a table sized for
/// the *whole* function, so the emptying cost has no relation to the work done.
///
/// The execution contract is unchanged, and the generation is how it is
/// implemented rather than something it is traded against: every slot is
/// undefined at every entry, so a `Wait` still resumes as a `Jump` into an
/// empty table and a resumed block may read only its own parameters and what it
/// computes.
#[derive(Debug, Default, Clone)]
struct ValueTable {
    /// One slot per SSA value.
    slots: Vec<ValueSlot>,
    /// The generation being written now. Never zero once a run has started,
    /// which is what makes a never-written slot's zero stamp mean "undefined".
    current: u32,
}

/// One slot of a [`ValueTable`]: what was written, and when.
///
/// The stamp sits beside the value rather than in a table of its own, because
/// every read wants both — a separate stamp array would make each operand read
/// touch two cache lines instead of one, and would make the table two
/// allocations where a mixed-signal trial copies the whole scratch per trial.
#[derive(Debug, Clone)]
struct ValueSlot {
    /// The generation this slot was last written in.
    stamp: u32,
    /// Meaningful only when the stamp is the current generation; otherwise it
    /// is whatever some earlier activation left there.
    value: DigitalScalar,
}

impl ValueTable {
    /// Empty the table for a function with `len` values.
    ///
    /// Grows to the longest function it has been asked for and never shrinks:
    /// one scratch is shared by every process a host runs, so the table settles
    /// at the widest of them instead of being resized per activation. A slot
    /// beyond the current function's length is unreachable — every id comes
    /// from that function's own value list — and a slot within it carries an
    /// older generation's stamp, which is exactly "undefined".
    fn enter(&mut self, len: usize) {
        if self.slots.len() < len {
            self.slots.resize(
                len,
                ValueSlot {
                    stamp: 0,
                    value: DigitalScalar::Effect,
                },
            );
        }
        self.current = match self.current.checked_add(1) {
            Some(next) => next,
            // Four billion activations later. Every stamp goes back to the
            // never-written value and the generation restarts from one, so no
            // slot written before the wrap can be mistaken for one written
            // after it. The reset is O(|values|), once per 2^32 entries.
            None => {
                for slot in &mut self.slots {
                    slot.stamp = 0;
                }
                1
            }
        };
    }

    /// Record `value` as this activation's value for `id`.
    ///
    /// Overwriting is what releases whatever the slot held before, so a wide
    /// value from an earlier activation lives until the slot is used again
    /// rather than until the next entry.
    fn define(&mut self, id: ValueId, value: DigitalScalar) {
        let current = self.current;
        let slot = &mut self.slots[usize::from(id)];
        slot.value = value;
        slot.stamp = current;
    }

    /// This activation's value for `id`, if this activation gave it one.
    fn defined(&self, id: ValueId) -> Option<&DigitalScalar> {
        let slot = &self.slots[usize::from(id)];
        (slot.stamp == self.current).then_some(&slot.value)
    }

    /// The operand `id` names, borrowed.
    ///
    /// A miss is not by itself an error. Constants belong to no block — a
    /// `#delay` operand is pushed as a leaf because the `Wait` that consumes it
    /// is a terminator — so a value the table does not hold is read straight
    /// out of the function, which outlives the activation. Nothing is written
    /// back: a constant reference costs one match to rebuild, and caching one
    /// would cost a clone and a stamp write per entry to save that.
    fn get<'v>(
        &'v self,
        function: &'v CfgFunction,
        id: ValueId,
    ) -> Result<ScalarRef<'v>, DigitalEvalError> {
        if let Some(value) = self.defined(id) {
            return Ok(ScalarRef::of(value));
        }
        match &function.value(id).kind {
            CfgValueKind::FourStateConstant(value) => Ok(ScalarRef::FourState(value)),
            CfgValueKind::IntegerConstant(value) => Ok(ScalarRef::Integer(*value)),
            CfgValueKind::RealConstant(value) => Ok(ScalarRef::Real(*value)),
            // Every other leaf is an analog-domain one, and reporting it as
            // undefined would hide what it actually is.
            kind if is_leaf_kind(kind) => Err(DigitalEvalError::AnalogValueInProcess(id)),
            _ => Err(DigitalEvalError::UndefinedValue(id)),
        }
    }
}

/// One operand, borrowed out of wherever it lives.
///
/// The four-state case is a reference because it is the one with a payload
/// worth not copying — sixty-four bits inline, and a pair of heap planes above
/// that. The other three are one word each and are copied, which is why this is
/// not simply a `&DigitalScalar`: a constant read straight out of the function
/// has a `FourStateValue` to borrow but no `DigitalScalar` around it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ScalarRef<'v> {
    FourState(&'v FourStateValue),
    Integer(i32),
    Real(f64),
    Effect,
}

impl<'v> ScalarRef<'v> {
    fn of(scalar: &'v DigitalScalar) -> Self {
        match scalar {
            DigitalScalar::FourState(value) => Self::FourState(value),
            DigitalScalar::Integer(value) => Self::Integer(*value),
            DigitalScalar::Real(value) => Self::Real(*value),
            DigitalScalar::Effect => Self::Effect,
        }
    }

    /// The value, owned.
    ///
    /// Called only where a value has to outlive the borrow it came from: an
    /// edge argument, which is read before the binding that overwrites its
    /// slot, and a resume state's, which outlives the whole activation.
    fn into_owned(self) -> DigitalScalar {
        match self {
            Self::FourState(value) => DigitalScalar::FourState(value.clone()),
            Self::Integer(value) => DigitalScalar::Integer(value),
            Self::Real(value) => DigitalScalar::Real(value),
            Self::Effect => DigitalScalar::Effect,
        }
    }
}

/// Read an operand as four-state, borrowing it where there is one to borrow.
///
/// An integer widens to its 32 bits, which is the width IEEE 1364-2005 section
/// 3.2.1 gives one; that is the only case with no value to borrow, and the only
/// reason this answers a [`Cow`]. The lowering produces integers only as
/// `#delay` operands, so it is a defensive conversion rather than a path the
/// current front end takes.
///
/// A free function rather than a method so that a caller which has already
/// borrowed the interpreter's fields apart — a write, which needs the
/// environment at the same time — can still read its operand.
fn four_state_in<'v>(
    function: &'v CfgFunction,
    table: &'v ValueTable,
    id: ValueId,
) -> Result<Cow<'v, FourStateValue>, DigitalEvalError> {
    match table.get(function, id)? {
        ScalarRef::FourState(value) => Ok(Cow::Borrowed(value)),
        ScalarRef::Integer(value) => Ok(Cow::Owned(FourStateValue::from_u64(
            32,
            u64::from(value as u32),
        ))),
        // Not converted. Section 3.7's conversion is an explicit system task,
        // and the lowering refuses every mix it can see, so a real arriving
        // here is a disagreement rather than a program.
        ScalarRef::Real(_) => Err(DigitalEvalError::MixedValueDomains(id)),
        ScalarRef::Effect => Err(DigitalEvalError::EffectValueRead(id)),
    }
}

/// The working set one activation needs, kept across activations.
///
/// Everything here is *storage*, never state. The execution contract is
/// unchanged: a `Wait` resumes as a `Jump` into an empty value table, and
/// [`ValueTable::enter`] empties the table at every entry so that a resumed
/// block still reads nothing but its own parameters. What the contract does
/// not require is that the storage be *re-obtained* from the allocator each
/// time, and a kernel running a million activations of a five-instruction
/// process should pay for it once.
///
/// A caller with no scratch of its own can keep using [`start`] and [`resume`],
/// which make a temporary one; a kernel should own one per host and hand it to
/// [`start_in`] and [`resume_in`].
#[derive(Debug, Default, Clone)]
pub struct DigitalEvalScratch {
    /// One slot per SSA value, emptied at every entry into a function.
    table: ValueTable,
    /// Separate reusable values for a pure expression, never process state.
    expression: Option<Box<DigitalEvalScratch>>,
    event_identity: Option<[u8; 32]>,
    event_programs:
        HashMap<(DigitalProcessId, Option<DigitalRoutineId>, ValueId), Arc<DigitalEventProgram>>,
    /// Validated immutable layouts, shared by all accesses of the same shape.
    array_layouts: HashMap<Vec<(i64, i64)>, crate::array_index::UnpackedArrayLayout>,
    /// Immutable live-value lists, computed once per process that needs a sample.
    analog_read_plans: HashMap<DigitalProcessId, Arc<AnalogReadPlan>>,
    /// One control-flow edge's arguments, refilled per edge.
    arguments: Vec<DigitalScalar>,
    /// One concatenation's operands, refilled per node.
    operands: Vec<FourStateValue>,
    /// A spare sensitivity list for the next suspension to fill.
    terms: Vec<DigitalSensitivityTerm>,
    /// A spare argument list for the next suspension's resume state.
    resume: Vec<DigitalScalar>,
    /// Outputs of the system calls this activation made, by call node, read
    /// back by `DigitalCallOutput` in the same block.
    call_outputs: Vec<(ValueId, Vec<DigitalScalar>)>,
    /// The outputs of the task whose call last resumed, read back by
    /// `DigitalRoutineOutput`, and whether it completed.
    routine_outputs: Vec<DigitalScalar>,
    routine_completed: bool,
    /// Value tables of the callers of the running function, innermost last,
    /// and spares for the next function call to take.
    spare_tables: Vec<ValueTable>,
}

impl DigitalEvalScratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take back a sensitivity list a kernel has finished with.
    ///
    /// The list a suspension produced is the list the kernel subscribes with
    /// and then drops when the process wakes. Handed back here it becomes the
    /// buffer the *next* suspension fills, so a process that waits a million
    /// times allocates one list rather than a million.
    ///
    /// Keeps whichever buffer is larger, so the capacity settles at the
    /// widest sensitivity list the host has seen rather than oscillating.
    pub fn recycle_terms(&mut self, mut terms: Vec<DigitalSensitivityTerm>) {
        terms.clear();
        if terms.capacity() > self.terms.capacity() {
            self.terms = terms;
        }
    }

    /// Take back the argument list a resumption displaced.
    ///
    /// A resumption's own list arrives from the state and becomes the edge
    /// buffer; the buffer it displaces becomes the spare the *next* suspension
    /// fills, so the two lists trade places every activation and an `always`
    /// process allocates neither after its first pass. Keeps whichever is
    /// larger, for the reason [`recycle_terms`](Self::recycle_terms) does.
    fn recycle_resume(&mut self, mut arguments: Vec<DigitalScalar>) {
        arguments.clear();
        if arguments.capacity() > self.resume.capacity() {
            self.resume = arguments;
        }
    }
}

/// Run a process from its entry block.
pub fn start<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    environment: &mut E,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    start_in(
        plan,
        process,
        environment,
        &mut DigitalEvalScratch::new(),
        None,
    )
}

/// Run a process from its entry block, bounding how far it may go.
pub fn start_with_limit<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    environment: &mut E,
    step_limit: usize,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    start_in(
        plan,
        process,
        environment,
        &mut DigitalEvalScratch::new(),
        Some(step_limit),
    )
}

/// Run a process from its entry block against a caller-owned working set,
/// entering at most `step_limit` blocks when one is given.
///
/// Validate decoded or edited plans with [`CanonicalDigitalPlan::validate`]
/// before execution and keep them immutable. `process` must be borrowed from
/// `plan`; compiler-produced plans already satisfy the validation contract.
pub fn start_in<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    environment: &mut E,
    scratch: &mut DigitalEvalScratch,
    step_limit: Option<usize>,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    validate_process_membership(plan, process)?;
    let entry = process.function.entry;
    if !process.function.block(entry).params.is_empty() {
        return Err(DigitalEvalError::EntryBlockHasParameters(entry));
    }
    // An entry block takes no parameters, so there is nothing to bind and the
    // edge buffer starts empty.
    scratch.arguments.clear();
    Interpreter::new(plan, process, environment, scratch).run(entry, step_limit)
}

/// Resume a suspended process from a state a previous run produced.
pub fn resume<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    state: &DigitalResumeState,
    environment: &mut E,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    resume_in(
        plan,
        process,
        state.clone(),
        environment,
        &mut DigitalEvalScratch::new(),
        None,
    )
}

/// Resume a suspended process, bounding how far it may go.
///
/// The state is validated against the function rather than trusted: a kernel
/// that stored a state, recompiled, and resumed into the new function would
/// otherwise re-enter an unrelated block with plausible-looking arguments.
pub fn resume_with_limit<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    state: &DigitalResumeState,
    environment: &mut E,
    step_limit: usize,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    resume_in(
        plan,
        process,
        state.clone(),
        environment,
        &mut DigitalEvalScratch::new(),
        Some(step_limit),
    )
}

/// Resume a suspended process against a caller-owned working set.
/// The plan has the same validation and immutability contract as [`start_in`].
///
/// The state arrives **by value**, which is the whole point: its argument list
/// is the one the previous suspension built, and taking ownership lets the same
/// allocation carry the next suspension's arguments back out. A kernel that
/// holds the state in a slot already has it by value — it takes it out of the
/// slot to run the process and puts a new one back.
pub fn resume_in<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    state: DigitalResumeState,
    environment: &mut E,
    scratch: &mut DigitalEvalScratch,
    step_limit: Option<usize>,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    if state.process != process.id {
        return Err(DigitalEvalError::ResumeProcessMismatch {
            expected: process.id,
            found: state.process,
        });
    }
    validate_process_membership(plan, process)?;
    if state.plan_identity != plan.content_identity {
        return Err(DigitalEvalError::ResumePlanMismatch);
    }
    let blocks = match state.routine {
        Some(routine) => plan
            .routine(routine)
            .ok_or(DigitalEvalError::InvalidRoutineCall {
                routine,
                detail: "the plan does not declare it",
            })?
            .function
            .blocks
            .len(),
        None => process.function.blocks.len(),
    };
    if usize::from(state.block) >= blocks {
        return Err(DigitalEvalError::ResumeBlockOutOfRange {
            block: state.block,
            blocks,
        });
    }
    let block = state.block;
    // The state's list becomes this entry's edge buffer, and the buffer it
    // displaces becomes the spare the next suspension fills.
    let displaced = std::mem::replace(&mut scratch.arguments, state.arguments);
    scratch.recycle_resume(displaced);
    // Only a task's return completes it. A thread resumed straight into an
    // enable's resume block left a disabled task, which copies nothing back.
    scratch.routine_completed = false;
    let mut interpreter = Interpreter::new(plan, process, environment, scratch);
    interpreter.unwinding = state.unwinding;
    if state.routine.is_some() || !state.callers.is_empty() {
        interpreter.restore_frames(state.routine, state.slots, state.callers)?;
    }
    match state.analog_instruction {
        Some(instruction) => {
            interpreter.restore_analog_read(block, instruction)?;
            interpreter.run_from(block, instruction, step_limit)
        }
        None => interpreter.run(block, step_limit),
    }
}

/// Run a `$strobe`/`$monitor` argument function (IEEE 1364-2005 sections
/// 17.1.2 and 17.1.3): evaluate the arguments now, in the monitor region, and
/// hand them to the environment through the site's own task call.
///
/// The function reads only signals and never suspends, so it runs outside
/// any activation of the process it belongs to; that process supplies its
/// module's time unit to `$time` and `%t`.
pub fn run_observer<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    observer: usize,
    environment: &mut E,
    scratch: &mut DigitalEvalScratch,
) -> Result<(), DigitalEvalError> {
    if plan.content_identity == [0; 32] {
        return Err(DigitalEvalError::UnsealedPlan);
    }
    let Some(observer) = plan.observers.get(observer) else {
        return Err(DigitalEvalError::InvalidSystemCall(ValueId::from(0usize)));
    };
    let process = plan
        .process(observer.process)
        .ok_or(DigitalEvalError::ProcessNotInPlan(observer.process))?;
    let function = &observer.function;
    if !function.block(function.entry).params.is_empty() {
        return Err(DigitalEvalError::EntryBlockHasParameters(function.entry));
    }
    scratch.arguments.clear();
    match Interpreter::with_function(plan, process, function, environment, scratch)
        .run(function.entry, Some(function.blocks.len()))?
    {
        DigitalProcessOutcome::Finished => Ok(()),
        DigitalProcessOutcome::Suspended(_)
        | DigitalProcessOutcome::Halted(_)
        | DigitalProcessOutcome::Forked(_)
        | DigitalProcessOutcome::Disabling(_) => {
            Err(DigitalEvalError::InvalidSystemCall(ValueId::from(0usize)))
        }
    }
}

/// Evaluate the right-hand side of the `force` or procedural `assign`
/// statement `site` (IEEE 1364-2005 section 9.3) against the environment's
/// current signal values.
///
/// The value is the targets' total width, or a real for a real target. The
/// function only reads (the plan validator holds it to that), so evaluating it
/// has no effect but the value.
pub fn evaluate_override<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    site: DigitalOverrideId,
    environment: &mut E,
    scratch: &mut DigitalEvalScratch,
) -> Result<DigitalScalar, DigitalEvalError> {
    if plan.content_identity == [0; 32] {
        return Err(DigitalEvalError::UnsealedPlan);
    }
    let value = plan
        .overrides
        .get(site.index())
        .and_then(|entry| entry.value.as_ref())
        .ok_or_else(|| DigitalEvalError::OverrideUnavailable {
            site,
            detail: "the plan declares no right-hand side for it".into(),
        })?;
    let process = &value.evaluator;
    let function = &process.function;
    if !function.block(function.entry).params.is_empty() {
        return Err(DigitalEvalError::EntryBlockHasParameters(function.entry));
    }
    scratch.arguments.clear();
    match Interpreter::with_function(plan, process, function, environment, scratch)
        .run(function.entry, None)?
    {
        DigitalProcessOutcome::Finished => scratch
            .table
            .get(function, value.result)
            .map(ScalarRef::into_owned),
        _ => Err(DigitalEvalError::OverrideUnavailable {
            site,
            detail: "its right-hand side suspended".into(),
        }),
    }
}

// The containing artifact is validated before publication; this check remains
// constant-time on every activation. Callers must keep that plan immutable.
fn validate_process_membership(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
) -> Result<(), DigitalEvalError> {
    if plan
        .process(process.id)
        .is_none_or(|member| !std::ptr::eq(member, process))
    {
        return Err(DigitalEvalError::ProcessNotInPlan(process.id));
    }
    if plan.content_identity == [0; 32] {
        return Err(DigitalEvalError::UnsealedPlan);
    }
    Ok(())
}

/// Evaluate a closed compiler expression through the process arithmetic rules.
/// No clock, net, analog input, state write or deferred effect is available.
pub(crate) fn evaluate_constant_expression(
    function: CfgFunction,
    result: ValueId,
    span: super::SourceSpanRef,
    routines: Vec<super::digital::DigitalRoutine>,
) -> Result<DigitalScalar, DigitalEvalError> {
    struct ConstantEnvironment {
        wrote: bool,
    }
    impl DigitalEnvironment for ConstantEnvironment {
        fn read_clock(&self) -> Option<DigitalClock> {
            None
        }
        fn read_signal(&self, _: DigitalSignalId) -> Option<FourStateValue> {
            None
        }
        fn write_signal(&mut self, _: DigitalSignalId, _: FourStateValue) {
            self.wrote = true;
        }
        fn defer_update(&mut self, _: DigitalDeferredUpdate) {
            self.wrote = true;
        }
        fn write_real_signal(&mut self, _: DigitalSignalId, _: f64) {
            self.wrote = true;
        }
        fn read_real_signal(&self, _: DigitalSignalId) -> Option<f64> {
            None
        }
        fn read_analog_potential(&self, _: DigitalAnalogProbeId) -> Option<f64> {
            None
        }
        fn drive_real_signal(&mut self, _: DigitalRealDrive) {
            self.wrote = true;
        }
        fn drive_signal(&mut self, _: DigitalDrive) {
            self.wrote = true;
        }
    }
    let process = CfgDigitalProcess {
        time_scale: Default::default(),
        id: 0usize.into(),
        kind: super::digital::DigitalProcessKind::Initial,
        function,
        static_sensitivity: None,
        span,
        origin: None,
    };
    // The functions a constant function call reaches (IEEE 1364-2005 section
    // 10.4.5); their loops run as a process's do. Without them the expression
    // is straight-line code and enters each block at most once.
    let step_limit = routines.is_empty().then_some(process.function.blocks.len());
    let plan = CanonicalDigitalPlan {
        routines,
        ..Default::default()
    };
    let mut environment = ConstantEnvironment { wrote: false };
    let mut scratch = DigitalEvalScratch::new();
    let outcome = Interpreter::new(&plan, &process, &mut environment, &mut scratch)
        .run(process.function.entry, step_limit);
    if !matches!(outcome?, DigitalProcessOutcome::Finished) || environment.wrote {
        return Err(DigitalEvalError::InvalidEventExpression {
            value: result,
            detail: "a parameter expression must finish without runtime effects".into(),
        });
    }
    scratch
        .table
        .get(&process.function, result)
        .map(ScalarRef::into_owned)
}

/// A real nettype's resolution function, made ready to run (IEEE 1800-2017
/// section 6.6.7).
///
/// Built once per function and kept by the host, because what the
/// interpreter needs of it — a plan holding its routines and a process
/// holding its entry — is the same on every call, and a net resolved at
/// every settle cannot afford to build either again. Only the driver values
/// and the working set change from call to call.
pub struct RealResolverRuntime {
    name: smol_str::SmolStr,
    plan: CanonicalDigitalPlan,
    process: CfgDigitalProcess,
    result: ValueId,
}

impl RealResolverRuntime {
    /// Prepare `resolver` to be called.
    pub fn new(resolver: &super::digital::DigitalRealResolver) -> Self {
        Self {
            name: resolver.name.clone(),
            plan: CanonicalDigitalPlan {
                scopes: resolver.scopes.clone(),
                routines: resolver.routines.clone(),
                ..Default::default()
            },
            process: CfgDigitalProcess {
                time_scale: Default::default(),
                id: 0usize.into(),
                kind: super::digital::DigitalProcessKind::Initial,
                function: resolver.function.clone(),
                static_sensitivity: None,
                span: resolver.span,
                origin: None,
            },
            result: resolver.result,
        }
    }

    /// The function's name as its author wrote it, for a message about a
    /// call that failed.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Call the function over the values of one net's drivers.
    ///
    /// `scratch` is the caller's so that a host resolving one net many times
    /// reuses one working set. It must not be shared between two different
    /// functions: each carries its body in a plan of its own, and those
    /// plans are alike enough -- one process, numbered zero, and no content
    /// identity -- that a set carried across from another function would be
    /// taken for this one's and its held values read as this one's.
    ///
    /// No step limit is imposed: a resolution function that cannot finish is
    /// an author's endless loop, and capping it would answer a net with a
    /// number the function never returned.
    pub fn resolve(
        &self,
        drivers: &[f64],
        scratch: &mut DigitalEvalScratch,
    ) -> Result<f64, DigitalEvalError> {
        /// Nothing of the design: the function's whole input is the driver
        /// array, and anything it writes makes the call an effect rather
        /// than a resolution.
        struct ResolutionEnvironment<'d> {
            drivers: &'d [f64],
            wrote: bool,
        }
        impl DigitalEnvironment for ResolutionEnvironment<'_> {
            fn resolution_drivers(&self) -> &[f64] {
                self.drivers
            }
            fn read_clock(&self) -> Option<DigitalClock> {
                None
            }
            fn read_signal(&self, _: DigitalSignalId) -> Option<FourStateValue> {
                None
            }
            fn write_signal(&mut self, _: DigitalSignalId, _: FourStateValue) {
                self.wrote = true;
            }
            fn defer_update(&mut self, _: DigitalDeferredUpdate) {
                self.wrote = true;
            }
            fn write_real_signal(&mut self, _: DigitalSignalId, _: f64) {
                self.wrote = true;
            }
            fn read_real_signal(&self, _: DigitalSignalId) -> Option<f64> {
                None
            }
            fn read_analog_potential(&self, _: DigitalAnalogProbeId) -> Option<f64> {
                None
            }
            fn drive_real_signal(&mut self, _: DigitalRealDrive) {
                self.wrote = true;
            }
            fn drive_signal(&mut self, _: DigitalDrive) {
                self.wrote = true;
            }
        }
        let mut environment = ResolutionEnvironment {
            drivers,
            wrote: false,
        };
        let outcome = Interpreter::new(&self.plan, &self.process, &mut environment, scratch)
            .run(self.process.function.entry, None);
        let refuse = |detail: String| DigitalEvalError::InvalidEventExpression {
            value: self.result,
            detail,
        };
        if !matches!(outcome?, DigitalProcessOutcome::Finished) || environment.wrote {
            return Err(refuse(
                "a resolution function must finish without runtime effects".into(),
            ));
        }
        match scratch.table.get(&self.process.function, self.result)? {
            ScalarRef::Real(value) => Ok(value),
            other => Err(refuse(format!(
                "a resolution function returns a real, and this one answered {other:?}"
            ))),
        }
    }
}
struct Interpreter<'a, 's, E: ?Sized> {
    plan: &'a CanonicalDigitalPlan,
    process: &'a CfgDigitalProcess,
    function: &'a CfgFunction,
    environment: &'a mut E,
    /// The reused working set. Its value table is one slot per SSA value and is
    /// empty at every entry into the function — the generation bump in
    /// [`ValueTable::enter`] is what empties it.
    ///
    /// Emptied rather than carried across a suspension because a `Wait` resumes
    /// as a `Jump`: the only values a resumed block may read are its own
    /// parameters and whatever it computes. A table that survived would let a
    /// process read a value the lowering never routed through a parameter, and
    /// the bug would surface as a backend that disagreed.
    scratch: &'s mut DigitalEvalScratch,
    /// Set by a system task that ends the thread; checked after each
    /// instruction so nothing after the call runs.
    halted: Option<DigitalSystemCallId>,
    /// The routine the running frame belongs to; `None` for the process's
    /// (or an observer's) own function.
    routine: Option<DigitalRoutineId>,
    /// The running frame's automatic slots.
    slots: Vec<DigitalScalar>,
    /// The module time unit `$time` and `%t` use in the running frame.
    time_scale: crate::time_scale::ModuleTimeScale,
    /// The frames below the running one, innermost last.
    frames: Vec<Frame<'a>>,
    /// The disabled named block the thread is leaving, until its unwinding
    /// test reads true.
    unwinding: Option<DigitalScopeId>,
}

/// A frame below the running one.
enum Frame<'a> {
    /// A task enable, waiting for the task to end.
    Task {
        routine: Option<DigitalRoutineId>,
        function: &'a CfgFunction,
        time_scale: crate::time_scale::ModuleTimeScale,
        ret: BlockId,
        arguments: Vec<DigitalScalar>,
        slots: Vec<DigitalScalar>,
    },
    /// A function call in the middle of a block, with the caller's values.
    Function {
        routine: Option<DigitalRoutineId>,
        function: &'a CfgFunction,
        time_scale: crate::time_scale::ModuleTimeScale,
        block: BlockId,
        instruction: usize,
        call: ValueId,
        table: ValueTable,
        slots: Vec<DigitalScalar>,
        call_outputs: usize,
    },
}

/// The value a frame slot or a variable of this type holds before anything
/// writes it: all `x` bits (IEEE 1364-2005 section 4.2.2), or a real zero.
fn default_scalar(value_type: CfgValueType) -> DigitalScalar {
    match value_type {
        CfgValueType::Real => DigitalScalar::Real(0.0),
        CfgValueType::FourState { width } => {
            DigitalScalar::FourState(FourStateValue::splat(width, FourStateBit::Unknown))
        }
        CfgValueType::Integer => DigitalScalar::Integer(0),
        _ => DigitalScalar::Effect,
    }
}

impl<'a, 's, E: DigitalEnvironment + ?Sized> Interpreter<'a, 's, E> {
    fn routine_of(
        &self,
        routine: DigitalRoutineId,
    ) -> Result<&'a super::digital::DigitalRoutine, DigitalEvalError> {
        self.plan
            .routine(routine)
            .ok_or(DigitalEvalError::InvalidRoutineCall {
                routine,
                detail: "the plan does not declare it",
            })
    }

    /// The function and time unit of a frame running `routine`.
    fn frame_function(
        &self,
        routine: Option<DigitalRoutineId>,
    ) -> Result<(&'a CfgFunction, crate::time_scale::ModuleTimeScale), DigitalEvalError> {
        Ok(match routine {
            Some(routine) => {
                let routine = self.routine_of(routine)?;
                (&routine.function, routine.time_scale)
            }
            None => (&self.process.function, self.process.time_scale),
        })
    }

    /// Make `routine` the running frame and copy the inputs into its storage
    /// (IEEE 1364-2005 section 10.2.2). The caller has saved its own frame.
    fn enter_routine(
        &mut self,
        id: DigitalRoutineId,
        inputs: Vec<DigitalScalar>,
    ) -> Result<BlockId, DigitalEvalError> {
        let routine = self.routine_of(id)?;
        self.function = &routine.function;
        self.routine = Some(id);
        self.time_scale = routine.time_scale;
        self.slots = routine
            .frame_slots
            .iter()
            .map(|slot| default_scalar(*slot))
            .collect();
        self.scratch.table.enter(routine.function.values.len());
        let mut inputs = inputs.into_iter();
        for param in routine.inputs() {
            let value = inputs.next().ok_or(DigitalEvalError::InvalidRoutineCall {
                routine: id,
                detail: "too few arguments",
            })?;
            self.store(id, param, value)?;
        }
        if inputs.next().is_some() {
            return Err(DigitalEvalError::InvalidRoutineCall {
                routine: id,
                detail: "too many arguments",
            });
        }
        Ok(routine.function.entry)
    }

    /// Write a routine variable's storage.
    fn store(
        &mut self,
        id: DigitalRoutineId,
        param: &super::digital::DigitalRoutineParam,
        value: DigitalScalar,
    ) -> Result<(), DigitalEvalError> {
        use super::digital::DigitalRoutineStorage;
        match (param.storage, value) {
            (DigitalRoutineStorage::Slot(slot), value) => match self.slots.get_mut(slot as usize) {
                Some(stored) => *stored = value,
                None => {
                    return Err(DigitalEvalError::InvalidRoutineCall {
                        routine: id,
                        detail: "an argument names a slot outside its frame",
                    });
                }
            },
            (DigitalRoutineStorage::Signal(signal), DigitalScalar::Real(value)) => {
                self.environment.write_real_signal(signal, value);
            }
            (DigitalRoutineStorage::Signal(signal), DigitalScalar::FourState(value)) => {
                let width = self.signal(signal)?.width;
                let value = if value.width() == width {
                    value
                } else {
                    value.resized(width)
                };
                self.environment.write_signal(signal, value);
            }
            _ => {
                return Err(DigitalEvalError::InvalidRoutineCall {
                    routine: id,
                    detail: "an argument value has the wrong domain",
                });
            }
        }
        Ok(())
    }

    /// Read a routine variable's storage.
    fn load(
        &self,
        id: DigitalRoutineId,
        param: &super::digital::DigitalRoutineParam,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        use super::digital::DigitalRoutineStorage;
        match param.storage {
            DigitalRoutineStorage::Slot(slot) => {
                self.slots
                    .get(slot as usize)
                    .cloned()
                    .ok_or(DigitalEvalError::InvalidRoutineCall {
                        routine: id,
                        detail: "an argument names a slot outside its frame",
                    })
            }
            DigitalRoutineStorage::Signal(signal) => {
                let declared = self.signal(signal)?;
                if declared.kind.is_real() {
                    self.environment
                        .read_real_signal(signal)
                        .map(DigitalScalar::Real)
                        .ok_or(DigitalEvalError::SignalUnavailable(signal))
                } else {
                    read_signal(self.environment, declared).map(DigitalScalar::FourState)
                }
            }
        }
    }

    /// Call a function from the middle of `block`: save the caller's values
    /// and enter the callee, which runs to its `Return` without suspending.
    fn call_function(
        &mut self,
        id: DigitalRoutineId,
        args: &[ValueId],
        block: BlockId,
        instruction: usize,
        call: ValueId,
    ) -> Result<BlockId, DigitalEvalError> {
        if self.frames.len() >= MAX_CALL_DEPTH {
            return Err(DigitalEvalError::CallDepth);
        }
        let inputs = self.call_arguments(args)?;
        let spare = self.scratch.spare_tables.pop().unwrap_or_default();
        let table = std::mem::replace(&mut self.scratch.table, spare);
        self.frames.push(Frame::Function {
            routine: self.routine,
            function: self.function,
            time_scale: self.time_scale,
            block,
            instruction,
            call,
            table,
            slots: std::mem::take(&mut self.slots),
            call_outputs: self.scratch.call_outputs.len(),
        });
        self.enter_routine(id, inputs)
    }

    /// Enable a task: save the caller's live values for `ret` and enter it.
    fn call_task(
        &mut self,
        id: DigitalRoutineId,
        args: &[ValueId],
        ret: BlockId,
        ret_args: &[ValueId],
    ) -> Result<BlockId, DigitalEvalError> {
        if self.frames.len() >= MAX_CALL_DEPTH {
            return Err(DigitalEvalError::CallDepth);
        }
        let inputs = self.call_arguments(args)?;
        let arguments = self.call_arguments(ret_args)?;
        let params = self.function.block(ret).params.len();
        if arguments.len() != params {
            return Err(DigitalEvalError::ArgumentArityMismatch {
                target: ret,
                expected: params,
                found: arguments.len(),
            });
        }
        self.frames.push(Frame::Task {
            routine: self.routine,
            function: self.function,
            time_scale: self.time_scale,
            ret,
            arguments,
            slots: std::mem::take(&mut self.slots),
        });
        self.enter_routine(id, inputs)
    }

    /// Reach `fork`: hand the kernel one start state per branch and the state
    /// to resume at the join. A child runs in the parent's routine frame, as
    /// its bottom frame: the branch's `Return` ends the child, never the
    /// routine.
    fn fork(
        &mut self,
        branches: &[BlockId],
        join: BlockId,
        join_args: &[ValueId],
    ) -> Result<DigitalProcessOutcome, DigitalEvalError> {
        let branches = branches
            .iter()
            .map(|branch| DigitalResumeState {
                plan_identity: self.plan.content_identity,
                process: self.process.id,
                block: *branch,
                analog_instruction: None,
                arguments: Vec::new(),
                routine: self.routine,
                slots: self.slots.clone(),
                callers: Vec::new(),
                unwinding: None,
            })
            .collect();
        Ok(DigitalProcessOutcome::Forked(DigitalFork {
            branches,
            join: self.leave_at(join, join_args)?,
        }))
    }

    /// Reach `disable`: hand the kernel the target and the state the thread
    /// goes on in.
    fn disable(
        &mut self,
        target: DigitalDisableTarget,
        resume: BlockId,
        resume_args: &[ValueId],
    ) -> Result<DigitalProcessOutcome, DigitalEvalError> {
        Ok(DigitalProcessOutcome::Disabling(DigitalDisable {
            target,
            resume: self.leave_at(resume, resume_args)?,
        }))
    }

    /// Hand the running thread to the kernel, to go on at `block` with these
    /// values and every frame it has.
    fn leave_at(
        &mut self,
        block: BlockId,
        args: &[ValueId],
    ) -> Result<DigitalResumeState, DigitalEvalError> {
        let arguments = self.call_arguments(args)?;
        let params = self.function.block(block).params.len();
        if arguments.len() != params {
            return Err(DigitalEvalError::ArgumentArityMismatch {
                target: block,
                expected: params,
                found: arguments.len(),
            });
        }
        Ok(DigitalResumeState {
            plan_identity: self.plan.content_identity,
            process: self.process.id,
            block,
            analog_instruction: None,
            arguments,
            routine: self.routine,
            slots: std::mem::take(&mut self.slots),
            callers: self.suspended_callers()?,
            unwinding: None,
        })
    }

    /// End the running routine's activation and return to its caller; `None`
    /// when the running frame is the bottom one.
    fn return_from_routine(&mut self) -> Result<Option<(BlockId, usize)>, DigitalEvalError> {
        let Some(frame) = self.frames.pop() else {
            return Ok(None);
        };
        let Some(id) = self.routine else {
            return Err(DigitalEvalError::InvalidRoutineCall {
                routine: DigitalRoutineId(u32::MAX),
                detail: "a frame returned to a caller without a routine",
            });
        };
        let routine = self.routine_of(id)?;
        match frame {
            Frame::Function {
                routine: caller,
                function,
                time_scale,
                block,
                instruction,
                call,
                table,
                slots,
                call_outputs,
            } => {
                let result =
                    routine
                        .result
                        .as_ref()
                        .ok_or(DigitalEvalError::InvalidRoutineCall {
                            routine: id,
                            detail: "a task was called as a function",
                        })?;
                let value = self.load(id, result)?;
                let callee = std::mem::replace(&mut self.scratch.table, table);
                self.scratch.spare_tables.push(callee);
                self.scratch.call_outputs.truncate(call_outputs);
                self.routine = caller;
                self.function = function;
                self.time_scale = time_scale;
                self.slots = slots;
                self.scratch.table.define(call, value);
                Ok(Some((block, instruction + 1)))
            }
            Frame::Task {
                routine: caller,
                function,
                time_scale,
                ret,
                arguments,
                slots,
            } => {
                let mut outputs = std::mem::take(&mut self.scratch.routine_outputs);
                outputs.clear();
                for param in routine.outputs() {
                    outputs.push(self.load(id, param)?);
                }
                self.scratch.routine_outputs = outputs;
                self.scratch.routine_completed = true;
                self.routine = caller;
                self.function = function;
                self.time_scale = time_scale;
                self.slots = slots;
                self.scratch.table.enter(function.values.len());
                self.scratch.call_outputs.clear();
                self.scratch.arguments = arguments;
                self.bind(ret)?;
                Ok(Some((ret, 0)))
            }
        }
    }

    /// The task-enable frames below a suspension, outermost first. A function
    /// never suspends, so a function frame here is a malformed plan.
    fn suspended_callers(&mut self) -> Result<Vec<DigitalCallerFrame>, DigitalEvalError> {
        std::mem::take(&mut self.frames)
            .into_iter()
            .map(|frame| match frame {
                Frame::Task {
                    routine,
                    ret,
                    arguments,
                    slots,
                    ..
                } => Ok(DigitalCallerFrame {
                    routine,
                    ret,
                    arguments,
                    slots,
                }),
                Frame::Function { routine, .. } => Err(DigitalEvalError::InvalidRoutineCall {
                    routine: routine.unwrap_or(DigitalRoutineId(u32::MAX)),
                    detail: "a function suspended",
                }),
            })
            .collect()
    }

    /// Restore a suspended thread's frames: the running one and its callers.
    fn restore_frames(
        &mut self,
        routine: Option<DigitalRoutineId>,
        slots: Vec<DigitalScalar>,
        callers: Vec<DigitalCallerFrame>,
    ) -> Result<(), DigitalEvalError> {
        let (function, time_scale) = self.frame_function(routine)?;
        self.function = function;
        self.time_scale = time_scale;
        self.routine = routine;
        self.slots = slots;
        self.scratch.table.enter(function.values.len());
        self.frames.clear();
        for caller in callers {
            let (function, time_scale) = self.frame_function(caller.routine)?;
            if usize::from(caller.ret) >= function.blocks.len() {
                return Err(DigitalEvalError::ResumeBlockOutOfRange {
                    block: caller.ret,
                    blocks: function.blocks.len(),
                });
            }
            self.frames.push(Frame::Task {
                routine: caller.routine,
                function,
                time_scale,
                ret: caller.ret,
                arguments: caller.arguments,
                slots: caller.slots,
            });
        }
        Ok(())
    }

    /// Call a function outside the block loop (an event expression observed
    /// after its process suspended): run it to completion on its own table.
    fn call_nested(
        &mut self,
        id: DigitalRoutineId,
        args: &[ValueId],
    ) -> Result<DigitalScalar, DigitalEvalError> {
        let inputs = self.call_arguments(args)?;
        let routine = self.routine_of(id)?;
        let result = routine
            .result
            .as_ref()
            .ok_or(DigitalEvalError::InvalidRoutineCall {
                routine: id,
                detail: "a task was called as a function",
            })?;
        let mut scratch = DigitalEvalScratch::new();
        let mut nested = Interpreter::with_function(
            self.plan,
            self.process,
            &routine.function,
            &mut *self.environment,
            &mut scratch,
        );
        let entry = nested.enter_routine(id, inputs)?;
        match nested.run(entry, None)? {
            DigitalProcessOutcome::Finished => nested.load(id, result),
            _ => Err(DigitalEvalError::InvalidRoutineCall {
                routine: id,
                detail: "a function must return without suspending or halting",
            }),
        }
    }

    fn new(
        plan: &'a CanonicalDigitalPlan,
        process: &'a CfgDigitalProcess,
        environment: &'a mut E,
        scratch: &'s mut DigitalEvalScratch,
    ) -> Self {
        Self::with_function(plan, process, &process.function, environment, scratch)
    }

    fn with_function(
        plan: &'a CanonicalDigitalPlan,
        process: &'a CfgDigitalProcess,
        function: &'a CfgFunction,
        environment: &'a mut E,
        scratch: &'s mut DigitalEvalScratch,
    ) -> Self {
        // A generation bump rather than a clear: the observable state is the
        // same table an allocation would have produced — every slot empty —
        // and it costs one increment instead of one pass over the function's
        // whole value list.
        scratch.table.enter(function.values.len());
        if scratch.event_identity != Some(plan.content_identity) {
            scratch.event_programs.clear();
            scratch.array_layouts.clear();
            scratch.analog_read_plans.clear();
            scratch.event_identity = Some(plan.content_identity);
        }
        scratch.call_outputs.clear();
        Self {
            plan,
            process,
            function,
            environment,
            scratch,
            halted: None,
            routine: None,
            slots: Vec::new(),
            time_scale: process.time_scale,
            frames: Vec::new(),
            unwinding: None,
        }
    }

    fn function(&self) -> &'a CfgFunction {
        self.function
    }

    fn run(
        &mut self,
        entry: BlockId,
        step_limit: Option<usize>,
    ) -> Result<DigitalProcessOutcome, DigitalEvalError> {
        // The entry arguments are already in the edge buffer: empty for a
        // start, and the resumed state's own list for a resumption.
        self.bind(entry)?;
        self.run_from(entry, 0, step_limit)
    }

    fn run_from(
        &mut self,
        entry: BlockId,
        mut first_instruction: usize,
        step_limit: Option<usize>,
    ) -> Result<DigitalProcessOutcome, DigitalEvalError> {
        let mut block = entry;
        let mut steps = 0;
        'blocks: loop {
            if let Some(limit) = step_limit
                && steps >= limit
            {
                return Err(DigitalEvalError::StepLimitExceeded(limit));
            }
            steps += 1;
            if steps % ABORT_POLL_INTERVAL == 0 && rspice_veriloga_runtime::loop_abort::aborted() {
                return Err(DigitalEvalError::Aborted);
            }
            // Re-read per block: a call or a return switches the running
            // function.
            let function = self.function();
            // A long run in one activation is legal, so it is not the run's
            // length that ends it early: it is standing where the graph has
            // no way out, which no later step can change.
            if steps % PROGRESS_CHECK_INTERVAL == 0
                && super::digital_progress::blocks_without_progress(
                    function,
                    super::digital_progress::DigitalProgress::Suspends,
                )[usize::from(block)]
            {
                return Err(DigitalEvalError::LoopNeverWaits);
            }
            for (index, instruction) in function
                .block(block)
                .instructions
                .iter()
                .enumerate()
                .skip(first_instruction)
            {
                if let CfgValueKind::DigitalCall { routine, args } =
                    &function.value(instruction.result).kind
                {
                    block = self.call_function(*routine, args, block, index, instruction.result)?;
                    first_instruction = 0;
                    continue 'blocks;
                }
                let value = match self.compute(instruction.result) {
                    Err(DigitalEvalError::AnalogProbeUnavailable(probe))
                        if matches!(
                            function.value(instruction.result).kind,
                            CfgValueKind::DigitalAnalogVariable { .. }
                        ) =>
                    {
                        return self.suspend_analog_read(block, index, probe);
                    }
                    value => value?,
                };
                self.scratch.table.define(instruction.result, value);
                if let Some(site) = self.halted {
                    return Ok(DigitalProcessOutcome::Halted(site));
                }
            }
            first_instruction = 0;

            match &function.block(block).terminator {
                CfgTerminator::Return => match self.return_from_routine()? {
                    Some((next, instruction)) => {
                        block = next;
                        first_instruction = instruction;
                    }
                    None => return Ok(DigitalProcessOutcome::Finished),
                },
                CfgTerminator::Unset => return Err(DigitalEvalError::UnterminatedBlock(block)),
                CfgTerminator::Wait {
                    wait: DigitalWait::Call { routine, args },
                    resume,
                    resume_args,
                } => {
                    block = self.call_task(*routine, args, *resume, resume_args)?;
                }
                CfgTerminator::Wait {
                    wait: DigitalWait::Fork { branches },
                    resume,
                    resume_args,
                } => return self.fork(branches, *resume, resume_args),
                CfgTerminator::Wait {
                    wait: DigitalWait::Disable { target },
                    resume,
                    resume_args,
                } => return self.disable(*target, *resume, resume_args),
                CfgTerminator::Jump { target, args } => {
                    self.cross(*target, args)?;
                    block = *target;
                }
                CfgTerminator::Branch {
                    condition,
                    then_target,
                    then_args,
                    else_target,
                    else_args,
                } => {
                    // IEEE 1364-2005 section 9.4: only a known-true condition
                    // takes the first branch. `x` and `z` take the else, the
                    // same as a plain zero.
                    let taken = truth(&*self.four_state(*condition)?) == FourStateBit::One;
                    let (target, args) = if taken {
                        (*then_target, then_args)
                    } else {
                        (*else_target, else_args)
                    };
                    self.cross(target, args)?;
                    block = target;
                }
                CfgTerminator::Wait {
                    wait,
                    resume,
                    resume_args,
                } => {
                    let Some(wait) = self.capture_wait(wait)? else {
                        self.cross(*resume, resume_args)?;
                        block = *resume;
                        continue;
                    };
                    // Evaluated here, not at resumption: these are the values
                    // the process had when it suspended, and the signals they
                    // came from may have moved by the time it wakes.
                    //
                    // Filled into the spare list the last resumption put back,
                    // which leaves with the suspension and returns as the edge
                    // buffer when the process wakes.
                    let mut arguments = std::mem::take(&mut self.scratch.resume);
                    arguments.clear();
                    for arg in resume_args {
                        // Cloned rather than borrowed: these outlive the
                        // activation that computed them.
                        arguments.push(self.scalar(*arg)?.into_owned());
                    }
                    let params = function.block(*resume).params.len();
                    if arguments.len() != params {
                        let found = arguments.len();
                        // Handed back rather than dropped, so a refusal does
                        // not also cost the spare its capacity.
                        self.scratch.recycle_resume(arguments);
                        return Err(DigitalEvalError::ArgumentArityMismatch {
                            target: *resume,
                            expected: params,
                            found,
                        });
                    }
                    let callers = self.suspended_callers()?;
                    return Ok(DigitalProcessOutcome::Suspended(DigitalSuspension {
                        wait,
                        resume: DigitalResumeState {
                            plan_identity: self.plan.content_identity,
                            process: self.process.id,
                            block: *resume,
                            analog_instruction: None,
                            arguments,
                            routine: self.routine,
                            slots: std::mem::take(&mut self.slots),
                            callers,
                            unwinding: None,
                        },
                    }));
                }
            }
        }
    }

    /// Evaluate one edge's arguments into the reused buffer and bind them.
    ///
    /// Read every argument before writing any parameter: a back edge that
    /// carries two variables past each other passes each one's value from
    /// before the edge, and binding in place would feed the first write into
    /// the second read.
    ///
    /// One pass, and the buffer never leaves the scratch: the value table and
    /// the edge buffer are different fields, so destructuring the scratch once
    /// borrows them apart and the fill reads the table it is not writing.
    fn cross(&mut self, target: BlockId, args: &[ValueId]) -> Result<(), DigitalEvalError> {
        let function = self.function();
        let DigitalEvalScratch {
            table, arguments, ..
        } = &mut *self.scratch;
        arguments.clear();
        for arg in args {
            match table.get(function, *arg) {
                // Cloned because the buffer has to hold the value across the
                // binding that is about to overwrite the slot it came from.
                Ok(value) => arguments.push(value.into_owned()),
                Err(error) => {
                    // Nothing has been bound, so the refusal leaves the table
                    // exactly as it found it; the buffer is emptied so no
                    // argument outlives the edge that read it.
                    arguments.clear();
                    return Err(error);
                }
            }
        }
        self.bind(target)
    }

    /// Bind the edge buffer to a block's parameters.
    ///
    /// The arity is checked before any parameter is written, so a mismatch is
    /// refused with the table untouched.
    fn bind(&mut self, target: BlockId) -> Result<(), DigitalEvalError> {
        let params = &self.function().block(target).params;
        let DigitalEvalScratch {
            table, arguments, ..
        } = &mut *self.scratch;
        if params.len() != arguments.len() {
            let found = arguments.len();
            arguments.clear();
            return Err(DigitalEvalError::ArgumentArityMismatch {
                target,
                expected: params.len(),
                found,
            });
        }
        for (param, value) in params.iter().zip(arguments.drain(..)) {
            table.define(*param, value);
        }
        Ok(())
    }

    /// Read a value, borrowed.
    ///
    /// Shared rather than exclusive access, which is what lets an operator read
    /// both its operands at once without copying either.
    fn scalar(&self, id: ValueId) -> Result<ScalarRef<'_>, DigitalEvalError> {
        self.scratch.table.get(self.function(), id)
    }

    /// A system call's evaluated operands, owned: the host keeps them past
    /// this activation (a `$strobe`'s values, a journaled record).
    fn call_arguments(&self, args: &[ValueId]) -> Result<Vec<DigitalScalar>, DigitalEvalError> {
        args.iter()
            .map(|argument| match self.scalar(*argument)? {
                ScalarRef::Effect => Err(DigitalEvalError::EffectValueRead(*argument)),
                value => Ok(value.into_owned()),
            })
            .collect()
    }

    /// Read a value as four-state.
    fn four_state(&self, id: ValueId) -> Result<Cow<'_, FourStateValue>, DigitalEvalError> {
        four_state_in(self.function(), &self.scratch.table, id)
    }

    /// Read a value as a real, and only as one.
    fn real(&self, id: ValueId) -> Result<f64, DigitalEvalError> {
        match self.scalar(id)? {
            ScalarRef::Real(value) => Ok(value),
            ScalarRef::FourState(_) | ScalarRef::Integer(_) => {
                Err(DigitalEvalError::MixedValueDomains(id))
            }
            ScalarRef::Effect => Err(DigitalEvalError::EffectValueRead(id)),
        }
    }

    fn integer(&self, id: ValueId) -> Result<i64, DigitalEvalError> {
        match self.scalar(id)? {
            ScalarRef::Integer(value) => Ok(i64::from(value)),
            // Waits consume converted design ticks. DigitalDelayTicks handles
            // the raw expression's X/Z and real conversion before this point.
            ScalarRef::FourState(value) => value
                .to_u64()
                .and_then(|bits| i64::try_from(bits).ok())
                .ok_or(DigitalEvalError::NonIntegerDelay(id)),
            // A raw real here is malformed IR: conversion was skipped.
            ScalarRef::Real(_) => Err(DigitalEvalError::NonIntegerDelay(id)),
            ScalarRef::Effect => Err(DigitalEvalError::EffectValueRead(id)),
        }
    }

    fn signal(&self, id: DigitalSignalId) -> Result<&'a DigitalSignal, DigitalEvalError> {
        self.plan
            .signal(id)
            .ok_or(DigitalEvalError::UndeclaredSignal(id))
    }

    fn array_element(
        &self,
        array: super::digital::DigitalArrayRef,
        index: ValueId,
        signed: bool,
    ) -> Result<Option<DigitalSignalId>, DigitalEvalError> {
        Ok(self
            .selection_index(index, signed)?
            .and_then(|index| array.element(index)))
    }

    fn selection_index(
        &self,
        index: ValueId,
        signed: bool,
    ) -> Result<Option<i64>, DigitalEvalError> {
        let index = match self.scalar(index)? {
            ScalarRef::Real(value) => crate::array_index::checked_rounded_i64(value).ok(),
            ScalarRef::Integer(value) => Some(i64::from(value)),
            ScalarRef::FourState(value) => value.bit_index(signed),
            ScalarRef::Effect => return Err(DigitalEvalError::EffectValueRead(index)),
        };
        Ok(index)
    }

    fn packed_write_target(
        &self,
        signal: DigitalSignalId,
        bounds: (i64, i64),
        select: super::digital::DigitalArrayWriteSelect,
    ) -> Result<Option<DigitalWriteTarget>, DigitalEvalError> {
        use super::digital::DigitalArrayWriteSelect;
        let declaration = self.signal(signal)?;
        let authored = super::VectorBounds {
            msb: bounds.0,
            lsb: bounds.1,
        };
        let actual = declaration.declared_range();
        let position = |index: i64| {
            if authored.msb >= authored.lsb {
                i128::from(index) - i128::from(authored.lsb)
            } else {
                i128::from(authored.lsb) - i128::from(index)
            }
        };
        let translate = |index: i64| {
            let offset = position(index);
            let index = if actual.msb >= actual.lsb {
                i128::from(actual.lsb) + offset
            } else {
                i128::from(actual.lsb) - offset
            };
            i64::try_from(index).map_err(|_| DigitalEvalError::InvalidWriteTarget(signal))
        };
        let Some(select) = self.resolve_indexed_select(select, authored)? else {
            return Ok(None);
        };
        let select = match select {
            DigitalArrayWriteSelect::Whole => DigitalWriteSelect::Whole,
            DigitalArrayWriteSelect::Bit { index, signed } => {
                let Some(index) = self
                    .selection_index(index, signed)?
                    .filter(|index| authored.contains(*index))
                else {
                    return Ok(None);
                };
                DigitalWriteSelect::Bit(translate(index)?)
            }
            DigitalArrayWriteSelect::Part { msb, lsb } => {
                let left = position(msb);
                let right = position(lsb);
                if left.max(right) < 0 || left.min(right) >= i128::from(declaration.width) {
                    return Ok(None);
                }
                DigitalWriteSelect::Part {
                    msb: translate(msb)?,
                    lsb: translate(lsb)?,
                }
            }
            DigitalArrayWriteSelect::Indexed { .. } => unreachable!("resolved to a part above"),
        };
        Ok(Some(DigitalWriteTarget { signal, select }))
    }

    /// Resolve an indexed part-select's run-time base to the constant part it
    /// names (IEEE 1364-2005 section 5.2.1). `None` when the base has `x` or
    /// `z` bits or names no representable index: such a write has no effect.
    fn resolve_indexed_select(
        &self,
        select: super::digital::DigitalArrayWriteSelect,
        authored: super::VectorBounds,
    ) -> Result<Option<super::digital::DigitalArrayWriteSelect>, DigitalEvalError> {
        use super::digital::DigitalArrayWriteSelect;
        let DigitalArrayWriteSelect::Indexed {
            base,
            signed,
            width,
            ascending,
        } = select
        else {
            return Ok(Some(select));
        };
        Ok(self
            .selection_index(base, signed)?
            .and_then(|base| super::digital::indexed_part_bounds(authored, base, width, ascending))
            .map(|(msb, lsb)| DigitalArrayWriteSelect::Part { msb, lsb }))
    }

    fn array_write_target(
        &self,
        array: super::digital::DigitalArrayRef,
        index: ValueId,
        signed: bool,
        bounds: (i64, i64),
        select: super::digital::DigitalArrayWriteSelect,
    ) -> Result<Option<DigitalWriteTarget>, DigitalEvalError> {
        match self.array_element(array, index, signed)? {
            Some(signal) => self.packed_write_target(signal, bounds, select),
            None => Ok(None),
        }
    }

    fn blocking_write(
        &mut self,
        target: &DigitalWriteTarget,
        value: ValueId,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        if self.signal(target.signal)?.kind.is_real() {
            let value = self.real(value)?;
            self.environment.write_real_signal(target.signal, value);
        } else {
            let Interpreter {
                plan,
                function,
                environment,
                scratch,
                ..
            } = self;
            let value = four_state_in(function, &scratch.table, value)?;
            apply_write(plan, &mut **environment, target, &value)?;
        }
        Ok(DigitalScalar::Effect)
    }

    fn nonblocking_write(
        &mut self,
        target: &DigitalWriteTarget,
        value: ValueId,
        region: DigitalSchedulingRegion,
        wait: Option<DigitalWaitRequest>,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        // Both the scalar target and resized RHS are captured at encounter time.
        let signal = self.signal(target.signal)?;
        let value = if signal.kind.is_real() {
            DigitalUpdate::Real(self.real(value)?)
        } else {
            DigitalUpdate::FourState(
                self.four_state(value)?
                    .resized(target_width(signal, &target.select)?),
            )
        };
        self.environment.defer_update(DigitalDeferredUpdate {
            target: target.clone(),
            value,
            region,
            wait,
        });
        Ok(DigitalScalar::Effect)
    }

    fn capture_wait(
        &mut self,
        wait: &DigitalWait,
    ) -> Result<Option<DigitalWaitRequest>, DigitalEvalError> {
        Ok(Some(match wait {
            DigitalWait::Repeat { count, event } => {
                let count_value = super::digital_value::DigitalEventCount::new(
                    self.four_state(*count)?.into_owned(),
                );
                if count_value.is_zero() {
                    return Ok(None);
                }
                if !matches!(
                    event.as_ref(),
                    DigitalWait::Event(_) | DigitalWait::Expressions(_)
                ) {
                    return Err(DigitalEvalError::InvalidRepeatCount {
                        value: *count,
                        detail: "repeat requires one event control".into(),
                    });
                }
                let event = self.capture_wait(event)?.expect("non-repeated event wait");
                DigitalWaitRequest::Repeated {
                    count: count_value,
                    event: Box::new(event),
                }
            }
            DigitalWait::Event(terms) => {
                let mut spare = std::mem::take(&mut self.scratch.terms);
                spare.clone_from(terms);
                DigitalWaitRequest::Event(spare)
            }
            DigitalWait::Expressions(terms) => {
                DigitalWaitRequest::Expressions(self.capture_event_expressions(terms)?)
            }
            DigitalWait::Call { routine, .. } => {
                return Err(DigitalEvalError::InvalidRoutineCall {
                    routine: *routine,
                    detail: "a task enable is not an event control",
                });
            }
            DigitalWait::Fork { .. } | DigitalWait::Disable { .. } => {
                return Err(DigitalEvalError::InvalidEventExpression {
                    value: ValueId::from(0usize),
                    detail: "a fork or a disable is not an event control".into(),
                });
            }
            DigitalWait::Delay(delay) => {
                let ticks = self.integer(*delay)?;
                if ticks < 0 {
                    return Err(DigitalEvalError::InvalidDelay {
                        value: *delay,
                        delay: format!("of {ticks} design ticks"),
                        detail: "converted delay must be nonnegative",
                    });
                }
                DigitalWaitRequest::Delay(ticks)
            }
        }))
    }

    fn capture_event_expressions(
        &mut self,
        terms: &[DigitalEventExpression],
    ) -> Result<DigitalExpressionWait, DigitalEvalError> {
        let mut states = Vec::with_capacity(terms.len());
        let mut dependencies = std::collections::BTreeSet::new();
        for term in terms {
            let key = (self.process.id, self.routine, term.value);
            let program = match self.scratch.event_programs.get(&key) {
                Some(program) => Arc::clone(program),
                None => {
                    let (instructions, dependencies) =
                        super::digital_validate::event_expression_schedule(
                            self.function(),
                            term.value,
                        )
                        .map_err(|detail| {
                            DigitalEvalError::InvalidEventExpression {
                                value: term.value,
                                detail,
                            }
                        })?;
                    let program = Arc::new(DigitalEventProgram {
                        root: term.value,
                        instructions,
                        dependencies,
                    });
                    self.scratch
                        .event_programs
                        .insert(key, Arc::clone(&program));
                    program
                }
            };
            dependencies.extend(program.dependencies.iter().copied());
            if let Some(selection) = term.assignment {
                let range = selection.array.cell_range().ok_or_else(|| {
                    DigitalEvalError::InvalidEventExpression {
                        value: term.value,
                        detail: "invalid analog assignment-event array extent".into(),
                    }
                })?;
                dependencies.extend(range.map(DigitalSignalId::new));
            }
            states.push(DigitalExpressionState {
                assignment: term.assignment,
                previous: self.scalar(term.value)?.into_owned(),
                program,
                edge: term.edge,
            });
        }
        Ok(DigitalExpressionWait {
            plan_identity: self.plan.content_identity,
            process: self.process.id,
            routine: self.routine,
            states,
            dependencies: dependencies.into_iter().collect(),
        })
    }

    fn compute(&mut self, id: ValueId) -> Result<DigitalScalar, DigitalEvalError> {
        let kind = &self.function().value(id).kind;
        match kind {
            // These pure math nodes occur only in the closed compiler
            // expressions evaluated above. Published process validation
            // excludes analog CFG nodes from digital execution plans.
            CfgValueKind::Unary { op, input } => Ok(DigitalScalar::Real(
                super::cfg_eval::apply_unary(*op, self.real(*input)?),
            )),
            CfgValueKind::Binary { op, left, right } => Ok(DigitalScalar::Real(
                super::cfg_eval::apply_binary(*op, self.real(*left)?, self.real(*right)?),
            )),
            CfgValueKind::DigitalExpression { function, result } => {
                let mut storage = self.scratch.expression.take().unwrap_or_default();
                storage.arguments.clear();
                let mut interpreter = Interpreter::with_function(
                    self.plan,
                    self.process,
                    function,
                    self.environment,
                    &mut storage,
                );
                // Validation restricts expression functions to acyclic, pure
                // control flow. Even malformed input cannot run indefinitely.
                let outcome = interpreter.run(function.entry, Some(function.blocks.len()));
                let value = outcome.and_then(|outcome| match outcome {
                    DigitalProcessOutcome::Finished => storage
                        .table
                        .get(function, *result)
                        .map(ScalarRef::into_owned),
                    DigitalProcessOutcome::Suspended(_)
                    | DigitalProcessOutcome::Halted(_)
                    | DigitalProcessOutcome::Forked(_)
                    | DigitalProcessOutcome::Disabling(_) => {
                        Err(DigitalEvalError::InvalidEventExpression {
                            value: id,
                            detail: "an event expression must not suspend or halt".into(),
                        })
                    }
                });
                self.scratch.expression = Some(storage);
                value
            }
            CfgValueKind::DigitalRepeatCount { input, signed } => {
                let value = match self.scalar(*input)? {
                    ScalarRef::Real(value) => {
                        let count =
                            crate::integer_runtime::real_to_integer(value).map_err(|error| {
                                DigitalEvalError::InvalidRepeatCount {
                                    value: id,
                                    detail: error.to_string(),
                                }
                            })?;
                        FourStateValue::from_u64(32, count.max(0) as u64)
                    }
                    ScalarRef::Integer(value) => {
                        FourStateValue::from_u64(32, value as u32 as u64).repeat_count(*signed)
                    }
                    ScalarRef::FourState(value) => value.repeat_count(*signed),
                    ScalarRef::Effect => return Err(DigitalEvalError::EffectValueRead(*input)),
                };
                Ok(DigitalScalar::FourState(value))
            }
            CfgValueKind::DigitalDelayTicks { input, signed } => {
                let scale = self.time_scale;
                let precision = self.plan.timing.precision_exponent;
                let operand = self.scalar(*input)?;
                let ticks = match operand {
                    ScalarRef::Real(value) => scale.delay_ticks(value, precision),
                    ScalarRef::Integer(value) => {
                        scale.integer_delay_ticks(value as i64 as u64, precision)
                    }
                    ScalarRef::FourState(value) => {
                        scale.integer_delay_ticks(value.delay_units(*signed), precision)
                    }
                    ScalarRef::Effect => return Err(DigitalEvalError::EffectValueRead(*input)),
                }
                .map_err(|detail| DigitalEvalError::InvalidDelay {
                    value: id,
                    delay: match operand {
                        ScalarRef::Real(value) => value.to_string(),
                        ScalarRef::Integer(value) => value.to_string(),
                        ScalarRef::FourState(value) => value.spelling(),
                        ScalarRef::Effect => unreachable!("an effect is refused above"),
                    },
                    detail,
                })?;
                Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                    64,
                    ticks as u64,
                )))
            }
            CfgValueKind::DigitalDriverQuery { query, port, index } => {
                let index = if query.takes_index() {
                    match self.scalar(*index)? {
                        ScalarRef::Integer(value) => u64::try_from(value).ok(),
                        // A negative `integer` reads as a large index, past
                        // every driver.
                        ScalarRef::FourState(value) => value.to_u64(),
                        ScalarRef::Real(_) => None,
                        ScalarRef::Effect => {
                            return Err(DigitalEvalError::EffectValueRead(*index));
                        }
                    }
                } else {
                    Some(0)
                };
                let value = self
                    .environment
                    .driver_query(*port, *query, index)
                    .map_err(|detail| DigitalEvalError::DriverAccess { value: id, detail })?;
                if value.width() != query.bit_width() {
                    return Err(DigitalEvalError::DriverAccess {
                        value: id,
                        detail: format!(
                            "{} answered {} bits where it returns {}",
                            query.name(),
                            value.width(),
                            query.bit_width()
                        ),
                    });
                }
                Ok(DigitalScalar::FourState(value))
            }
            // The drivers of the net a resolution function is resolving
            // (IEEE 1800-2017 section 6.6.7). The array belongs to the
            // kernel, not to the function's frame, so both of these ask the
            // environment at the moment they run.
            CfgValueKind::DigitalResolverDriverCount => {
                let count = self.environment.resolution_drivers().len();
                Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                    32,
                    u32::try_from(count).unwrap_or(i32::MAX as u32).into(),
                )))
            }
            CfgValueKind::DigitalResolverDriver { index } => {
                let offset = match self.scalar(*index)? {
                    ScalarRef::Integer(value) => usize::try_from(value).ok(),
                    ScalarRef::FourState(value) => {
                        value.to_u64().and_then(|value| usize::try_from(value).ok())
                    }
                    ScalarRef::Real(_) => None,
                    ScalarRef::Effect => return Err(DigitalEvalError::EffectValueRead(*index)),
                };
                // Section 7.4.6: a read outside an unpacked array's bounds
                // answers the element type's default, which for `real` is
                // 0.0. A negative index, an `x` one and one past the last
                // driver all read as out of bounds.
                let value = offset
                    .and_then(|offset| self.environment.resolution_drivers().get(offset))
                    .copied()
                    .unwrap_or(0.0);
                Ok(DigitalScalar::Real(value))
            }
            CfgValueKind::DigitalTime { query } => {
                use super::digital::DigitalTimeQuery;
                let clock = self
                    .environment
                    .read_clock()
                    .ok_or(DigitalEvalError::ClockUnavailable)?;
                if !clock.absolute_seconds.is_finite() || clock.absolute_seconds < 0.0 {
                    return Err(DigitalEvalError::InvalidClock);
                }
                let divisor = self
                    .process
                    .time_scale
                    .ticks_per_unit(self.plan.timing.precision_exponent)
                    .map_err(|_| DigitalEvalError::InvalidClock)?;
                match query {
                    DigitalTimeQuery::AbsoluteTime => {
                        Ok(DigitalScalar::Real(clock.absolute_seconds))
                    }
                    DigitalTimeQuery::RealTime => {
                        Ok(DigitalScalar::Real(clock.tick as f64 / divisor as f64))
                    }
                    DigitalTimeQuery::Time | DigitalTimeQuery::ShortTime => {
                        // Round nonnegative time to the nearest module unit
                        // using integer division, including exact half units.
                        // No f64 round trip may lose the low bits of $time.
                        let remainder = clock.tick % divisor;
                        let rounded =
                            clock.tick / divisor + u64::from(remainder >= divisor - remainder);
                        Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                            query.bit_width().expect("integer time query"),
                            rounded,
                        )))
                    }
                }
            }
            CfgValueKind::FourStateConstant(value) => Ok(DigitalScalar::FourState(value.clone())),
            CfgValueKind::IntegerConstant(value) => Ok(DigitalScalar::Integer(*value)),
            CfgValueKind::DigitalArrayOffset {
                dimensions,
                indices,
            } => {
                if dimensions.len() != indices.len() {
                    return Err(DigitalEvalError::InvalidArrayShape(id));
                }
                if !self.scratch.array_layouts.contains_key(dimensions) {
                    let layout = crate::array_index::UnpackedArrayLayout::new(
                        dimensions,
                        crate::semantic::MAX_PARAMETER_ARRAY_ELEMENTS as usize,
                    )
                    .map_err(|_| DigitalEvalError::InvalidArrayShape(id))?;
                    self.scratch
                        .array_layouts
                        .insert(dimensions.clone(), layout);
                }
                let layout = &self.scratch.array_layouts[dimensions];
                let mut offset = 0usize;
                for (axis, &(index, signed)) in layout.axes().iter().zip(indices) {
                    let Some(index) = self.selection_index(index, signed)? else {
                        return Ok(DigitalScalar::FourState(FourStateValue::splat(
                            64,
                            FourStateBit::Unknown,
                        )));
                    };
                    let Ok(coordinate) = crate::array_index::checked_integer_array_slot(
                        index,
                        0,
                        axis.len(),
                        axis.left.min(axis.right),
                    ) else {
                        return Ok(DigitalScalar::FourState(FourStateValue::splat(
                            64,
                            FourStateBit::Unknown,
                        )));
                    };
                    offset += coordinate * axis.stride();
                }
                Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                    64,
                    offset as u64,
                )))
            }
            CfgValueKind::DigitalArrayRead {
                array,
                index,
                signed,
            } => {
                let element = self.array_element(*array, *index, *signed)?;
                let declaration = self.signal(array.base)?;
                if declaration.kind.is_real() {
                    // IEEE 1364-2005 section 5.2.2 makes an invalid index
                    // (outside the bounds, or with an x or z bit) read x,
                    // which a real cannot hold, and says no more. Read 0.0,
                    // as IEEE 1800-2017 Table 7-1 and Icarus do; a write
                    // through such an index changes nothing (below).
                    let value = match element {
                        Some(id) => self
                            .environment
                            .read_real_signal(id)
                            .ok_or(DigitalEvalError::SignalUnavailable(id))?,
                        None => 0.0,
                    };
                    Ok(DigitalScalar::Real(value))
                } else {
                    let value = match element {
                        Some(id) => read_signal(self.environment, self.signal(id)?)?,
                        None => FourStateValue::splat(declaration.width, FourStateBit::Unknown),
                    };
                    Ok(DigitalScalar::FourState(value))
                }
            }
            CfgValueKind::DigitalPackedBlockingWrite {
                signal,
                select,
                bounds,
                value,
            } => match self.packed_write_target(*signal, *bounds, *select)? {
                Some(target) => self.blocking_write(&target, *value),
                None => Ok(DigitalScalar::Effect),
            },
            CfgValueKind::DigitalPackedNonblockingWrite {
                signal,
                select,
                bounds,
                value,
                region,
                wait,
            } => {
                // Delay/event operands are evaluated even for an ignored target.
                let wait = match wait {
                    Some(wait) => self.capture_wait(wait)?,
                    None => None,
                };
                match self.packed_write_target(*signal, *bounds, *select)? {
                    Some(target) => self.nonblocking_write(&target, *value, *region, wait),
                    None => Ok(DigitalScalar::Effect),
                }
            }
            CfgValueKind::DigitalArrayBlockingWrite {
                array,
                bounds,
                index,
                signed,
                select,
                value,
            } => match self.array_write_target(*array, *index, *signed, *bounds, *select)? {
                Some(target) => self.blocking_write(&target, *value),
                None => Ok(DigitalScalar::Effect),
            },
            CfgValueKind::DigitalArrayNonblockingWrite {
                array,
                bounds,
                index,
                signed,
                select,
                value,
                region,
                wait,
            } => {
                // Capture controls even if an invalid target suppresses the update.
                let wait = match wait {
                    Some(wait) => self.capture_wait(wait)?,
                    None => None,
                };
                match self.array_write_target(*array, *index, *signed, *bounds, *select)? {
                    Some(target) => self.nonblocking_write(&target, *value, *region, wait),
                    None => Ok(DigitalScalar::Effect),
                }
            }
            CfgValueKind::DigitalSignalRead { signal } => {
                let signal = self.signal(*signal)?;
                Ok(DigitalScalar::FourState(read_signal(
                    self.environment,
                    signal,
                )?))
            }
            // A real constant is the analog body's leaf too, and is shared
            // rather than duplicated: it reads nothing and means the same
            // number in both halves of the language. A block parameter is
            // shared for the same reason.
            CfgValueKind::RealConstant(value) => Ok(DigitalScalar::Real(*value)),
            CfgValueKind::DigitalRealSignalRead { signal } => {
                let id = *signal;
                // Asked of the plan first, so an id the plan does not declare
                // reports as that rather than as an environment miss.
                self.signal(id)?;
                let value = self
                    .environment
                    .read_real_signal(id)
                    .ok_or(DigitalEvalError::SignalUnavailable(id))?;
                Ok(DigitalScalar::Real(value))
            }
            // Verilog-AMS LRM 2.4 section 7.3.3's probe of a continuous net
            // from a discrete context. Asked of the plan first, for the reason
            // a signal read is: a probe the plan does not declare reports as
            // that rather than as an environment miss.
            //
            // Which value the environment hands back is section 7.3.6.3's
            // question, and it is deliberately not asked here — the
            // interpreter has no clock to compare the two domains' against.
            CfgValueKind::DigitalAnalogVariable { probe, array_index } => {
                use super::digital::DigitalAnalogQuantity;
                let probe_id = if let Some(selection) = array_index {
                    let selected = match self.scalar(selection.index)? {
                        ScalarRef::Real(value) => crate::array_index::checked_rounded_i64(value).ok(),
                        ScalarRef::Integer(value) => Some(i64::from(value)),
                        ScalarRef::FourState(value) => value.bit_index(selection.signed),
                        ScalarRef::Effect => return Err(DigitalEvalError::EffectValueRead(selection.index)),
                    }.ok_or(DigitalEvalError::InvalidNumericConversion {
                        value: selection.index,
                        detail: "analog array index contains X/Z or is outside the signed 64-bit range",
                    })?;
                    let offset = i128::from(selected) - i128::from(selection.lower);
                    if offset < 0 || offset >= i128::from(selection.len) {
                        return Err(DigitalEvalError::InvalidNumericConversion {
                            value: selection.index,
                            detail: "analog array index is outside the declared bounds",
                        });
                    }
                    let slot = usize::from(*probe)
                        .checked_add(offset as usize)
                        .ok_or(DigitalEvalError::UndeclaredAnalogProbe(*probe))?;
                    let slot = u32::try_from(slot)
                        .map_err(|_| DigitalEvalError::UndeclaredAnalogProbe(*probe))?;
                    DigitalAnalogProbeId::new(slot)
                } else {
                    *probe
                };
                let declaration = self
                    .plan
                    .analog_probe(probe_id)
                    .ok_or(DigitalEvalError::UndeclaredAnalogProbe(probe_id))?;
                let value = self
                    .environment
                    .read_analog_variable(probe_id)
                    .ok_or(DigitalEvalError::AnalogProbeUnavailable(probe_id))?;
                if declaration.quantity == DigitalAnalogQuantity::IntegerVariable {
                    if !value.is_finite()
                        || value.fract() != 0.0
                        || value < f64::from(i32::MIN)
                        || value > f64::from(i32::MAX)
                    {
                        return Err(DigitalEvalError::InvalidNumericConversion {
                            value: id,
                            detail: "an analog integer sample must be a finite signed 32-bit integer",
                        });
                    }
                    Ok(DigitalScalar::FourState(FourStateValue::from_integer(
                        32,
                        value as i128,
                    )))
                } else {
                    Ok(DigitalScalar::Real(value))
                }
            }
            CfgValueKind::DigitalAnalogFlow { probe } => {
                let id = *probe;
                if self.plan.analog_probe(id).is_none() {
                    return Err(DigitalEvalError::UndeclaredAnalogProbe(id));
                }
                let value = self
                    .environment
                    .read_analog_flow(id)
                    .ok_or(DigitalEvalError::AnalogProbeUnavailable(id))?;
                Ok(DigitalScalar::Real(value))
            }
            CfgValueKind::DigitalAnalogPotential { probe } => {
                let id = *probe;
                if self.plan.analog_probe(id).is_none() {
                    return Err(DigitalEvalError::UndeclaredAnalogProbe(id));
                }
                let value = self
                    .environment
                    .read_analog_potential(id)
                    .ok_or(DigitalEvalError::AnalogProbeUnavailable(id))?;
                Ok(DigitalScalar::Real(value))
            }
            CfgValueKind::DigitalRealNegate { input } => {
                Ok(DigitalScalar::Real(-self.real(*input)?))
            }
            CfgValueKind::DigitalRealArithmetic { op, left, right } => {
                let (op, left, right) = (*op, *left, *right);
                let left = self.real(left)?;
                let right = self.real(right)?;
                Ok(DigitalScalar::Real(digital_value::real_arithmetic(
                    op, left, right,
                )))
            }
            CfgValueKind::DigitalRealCompare { op, left, right } => {
                let (op, left, right) = (*op, *left, *right);
                let left = self.real(left)?;
                let right = self.real(right)?;
                Ok(DigitalScalar::FourState(digital_value::real_compare(
                    op, left, right,
                )))
            }
            CfgValueKind::DigitalIntegerToReal { input, signed } => {
                let value = match self.scalar(*input)? {
                    // A digital-domain conversion: x and z bits read as 0.
                    ScalarRef::FourState(value) => value.to_real_unknown_as_zero(*signed),
                    ScalarRef::Integer(value) => Ok(value as f64),
                    ScalarRef::Real(_) => return Err(DigitalEvalError::MixedValueDomains(*input)),
                    ScalarRef::Effect => return Err(DigitalEvalError::EffectValueRead(*input)),
                }
                .map_err(|detail| DigitalEvalError::InvalidNumericConversion {
                    value: id,
                    detail,
                })?;
                Ok(DigitalScalar::Real(value))
            }
            CfgValueKind::DigitalRealToInteger { input, width } => {
                let real = self.real(*input)?;
                // An infinity or NaN has no integer: it converts to all `x`,
                // as Icarus converts it, rather than stopping the process.
                if !real.is_finite() {
                    return Ok(DigitalScalar::FourState(FourStateValue::splat(
                        *width,
                        FourStateBit::Unknown,
                    )));
                }
                let value = FourStateValue::from_real(*width, real).map_err(|detail| {
                    DigitalEvalError::InvalidNumericConversion { value: id, detail }
                })?;
                Ok(DigitalScalar::FourState(value))
            }
            CfgValueKind::DigitalSystemTask { site, args } => {
                let arguments = self.call_arguments(args)?;
                let outcome = self.environment.system_task(*site, &arguments)?;
                if outcome.control == DigitalTaskControl::Halt {
                    self.halted = Some(*site);
                }
                self.scratch.call_outputs.push((id, outcome.outputs));
                Ok(DigitalScalar::Effect)
            }
            CfgValueKind::DigitalSystemFunction { site, args } => {
                let arguments = self.call_arguments(args)?;
                let outcome = self.environment.system_function(*site, &arguments)?;
                self.scratch.call_outputs.push((id, outcome.outputs));
                Ok(outcome.value)
            }
            CfgValueKind::DigitalCallOutput { call, index } => self
                .scratch
                .call_outputs
                .iter()
                .rev()
                .find(|(owner, _)| owner == call)
                .and_then(|(_, outputs)| outputs.get(*index as usize))
                .cloned()
                .ok_or(DigitalEvalError::InvalidSystemCall(id)),
            CfgValueKind::DigitalCall { routine, args } => self.call_nested(*routine, args),
            CfgValueKind::DigitalRoutineOutput { index } => self
                .scratch
                .routine_outputs
                .get(*index as usize)
                .cloned()
                .ok_or(DigitalEvalError::UndefinedValue(id)),
            CfgValueKind::DigitalOverride { site } => {
                self.environment.procedural_override(*site)?;
                Ok(DigitalScalar::Effect)
            }
            CfgValueKind::DigitalRoutineCompleted => Ok(DigitalScalar::FourState(
                FourStateValue::from_u64(1, u64::from(self.scratch.routine_completed)),
            )),
            CfgValueKind::DigitalUnwinding { scope } => {
                let leaving = self.unwinding == Some(*scope);
                if leaving {
                    self.unwinding = None;
                }
                Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                    1,
                    u64::from(leaving),
                )))
            }
            CfgValueKind::FrameSlotRead { slot } => self
                .slots
                .get(*slot as usize)
                .cloned()
                .ok_or(DigitalEvalError::UndefinedValue(id)),
            CfgValueKind::FrameSlotWrite { slot, value } => {
                let value = self.scalar(*value)?.into_owned();
                match self.slots.get_mut(*slot as usize) {
                    Some(stored) => *stored = value,
                    None => return Err(DigitalEvalError::UndefinedValue(id)),
                }
                Ok(DigitalScalar::Effect)
            }
            CfgValueKind::DigitalPure { function, args } => match function {
                digital_value::DigitalPureFunction::Math(math) => {
                    if args.len() != math.arity() {
                        return Err(DigitalEvalError::InvalidSystemCall(id));
                    }
                    let mut operands = [0.0f64; 2];
                    for (slot, argument) in operands.iter_mut().zip(args) {
                        *slot = self.real(*argument)?;
                    }
                    Ok(DigitalScalar::Real(math.apply(&operands[..args.len()])))
                }
                digital_value::DigitalPureFunction::Clog2 => {
                    let [argument] = args.as_slice() else {
                        return Err(DigitalEvalError::InvalidSystemCall(id));
                    };
                    let value = self.four_state(*argument)?;
                    Ok(DigitalScalar::FourState(digital_value::clog2(
                        value.as_ref(),
                    )))
                }
            },
            // IEEE 754 bit-pattern operations are separate from numeric conversion.
            CfgValueKind::DigitalRealToBits { input } => {
                let value = self.real(*input)?;
                Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                    64,
                    value.to_bits(),
                )))
            }
            CfgValueKind::DigitalBitsToReal { input } => {
                let input = *input;
                let bits = self.four_state(input)?;
                // `to_u64` refuses a value with an unknown bit, which is
                // exactly the case this node has no answer for. Its `None` is
                // the refusal, reported under this node's own name rather than
                // turned into a number.
                let Some(bits) = bits.resized(64).to_u64() else {
                    return Err(DigitalEvalError::UnknownBitsToReal(input));
                };
                Ok(DigitalScalar::Real(f64::from_bits(bits)))
            }
            CfgValueKind::DigitalRealSelect {
                condition,
                then_value,
                else_value,
            } => {
                let (condition, then_value, else_value) = (*condition, *then_value, *else_value);
                let condition = truth(&*self.four_state(condition)?);
                let then_value = self.real(then_value)?;
                let else_value = self.real(else_value)?;
                Ok(DigitalScalar::Real(match condition {
                    FourStateBit::One => then_value,
                    FourStateBit::Zero => else_value,
                    FourStateBit::Unknown | FourStateBit::HighImpedance => 0.0,
                }))
            }
            CfgValueKind::DigitalBitwise { op, left, right } => {
                let (op, left, right) = (*op, *left, *right);
                let left = self.four_state(left)?;
                let right = self.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::bitwise(
                    op, &left, &right,
                )))
            }
            CfgValueKind::DigitalBitwiseNot { input } => {
                let input = self.four_state(*input)?;
                Ok(DigitalScalar::FourState(digital_value::bitwise_not(&input)))
            }
            CfgValueKind::DigitalLogical { op, left, right } => {
                let (op, left, right) = (*op, *left, *right);
                let left = self.four_state(left)?;
                let right = self.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::logical(
                    op, &left, &right,
                )))
            }
            CfgValueKind::DigitalLogicalNot { input } => {
                let input = self.four_state(*input)?;
                Ok(DigitalScalar::FourState(digital_value::logical_not(&input)))
            }
            CfgValueKind::DigitalEquality {
                left,
                right,
                negate,
                signed,
            } => {
                let (left, right, negate, signed) = (*left, *right, *negate, *signed);
                let left = self.four_state(left)?;
                let right = self.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::equality(
                    &left, &right, negate, signed,
                )))
            }
            CfgValueKind::DigitalCaseMatch {
                selector,
                label,
                kind,
                signed,
            } => {
                let (selector, label, kind, signed) = (*selector, *label, *kind, *signed);
                let selector = self.four_state(selector)?;
                let label = self.four_state(label)?;
                Ok(DigitalScalar::FourState(digital_value::case_match(
                    kind, &selector, &label, signed,
                )))
            }
            CfgValueKind::DigitalRelational {
                op,
                left,
                right,
                signed,
            } => {
                let (op, left, right, signed) = (*op, *left, *right, *signed);
                let left = self.four_state(left)?;
                let right = self.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::relational(
                    op, &left, &right, signed,
                )))
            }
            CfgValueKind::DigitalArithmetic {
                op,
                left,
                right,
                signed,
            } => {
                let (op, left, right, signed) = (*op, *left, *right, *signed);
                let left = self.four_state(left)?;
                let right = self.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::arithmetic(
                    op, &left, &right, signed,
                )))
            }
            CfgValueKind::DigitalPower {
                base,
                exponent,
                base_signed,
                exponent_signed,
            } => {
                let (base_signed, exponent_signed) = (*base_signed, *exponent_signed);
                let base = self.four_state(*base)?;
                let exponent = self.four_state(*exponent)?;
                Ok(DigitalScalar::FourState(digital_value::power(
                    &base,
                    &exponent,
                    base_signed,
                    exponent_signed,
                )))
            }
            CfgValueKind::DigitalShift { op, value, count } => {
                let (op, value, count) = (*op, *value, *count);
                let value = self.four_state(value)?;
                let count = self.four_state(count)?;
                Ok(DigitalScalar::FourState(digital_value::shift(
                    op, &value, &count,
                )))
            }
            CfgValueKind::DigitalBitSelect {
                input,
                index,
                bounds,
                signed,
            } => {
                let input = self.four_state(*input)?;
                let bit = self
                    .selection_index(*index, *signed)?
                    .map(|index| {
                        super::VectorBounds {
                            msb: bounds.0,
                            lsb: bounds.1,
                        }
                        .position_of(index)
                    })
                    .and_then(|position| u32::try_from(position).ok())
                    .filter(|position| *position < input.width())
                    .map_or(FourStateBit::Unknown, |position| input.bit(position));
                Ok(DigitalScalar::FourState(FourStateValue::splat(1, bit)))
            }
            CfgValueKind::DigitalPackedUpdate {
                input,
                bounds,
                select,
                value,
            } => {
                use super::digital::DigitalArrayWriteSelect;
                let mut current = self.four_state(*input)?.into_owned();
                let range = super::VectorBounds {
                    msb: bounds.0,
                    lsb: bounds.1,
                };
                let Some(select) = self.resolve_indexed_select(*select, range)? else {
                    return Ok(DigitalScalar::FourState(current));
                };
                let select = match select {
                    DigitalArrayWriteSelect::Whole => DigitalWriteSelect::Whole,
                    DigitalArrayWriteSelect::Bit { index, signed } => {
                        let Some(index) = self
                            .selection_index(index, signed)?
                            .filter(|index| range.contains(*index))
                        else {
                            return Ok(DigitalScalar::FourState(current));
                        };
                        DigitalWriteSelect::Bit(index)
                    }
                    DigitalArrayWriteSelect::Part { msb, lsb } => {
                        DigitalWriteSelect::Part { msb, lsb }
                    }
                    DigitalArrayWriteSelect::Indexed { .. } => {
                        unreachable!("resolved to a part above")
                    }
                };
                let width = select
                    .checked_width(range)
                    .ok_or(DigitalEvalError::InvalidPackedUpdate(id))?;
                let replacement = self.four_state(*value)?.resized(width);
                patch(&mut current, select.low_position(range), &replacement);
                Ok(DigitalScalar::FourState(current))
            }
            CfgValueKind::DigitalIndexedPartSelect {
                input,
                base,
                signed,
                bounds,
                width,
                ascending,
            } => {
                let range = super::VectorBounds {
                    msb: bounds.0,
                    lsb: bounds.1,
                };
                // The stored position of the part's least significant bit.
                let low = self
                    .selection_index(*base, *signed)?
                    .and_then(|base| {
                        super::digital::indexed_part_bounds(range, base, *width, *ascending)
                    })
                    .and_then(|(msb, lsb)| {
                        let msb = range.checked_position_of(msb)?;
                        Some(msb.min(range.checked_position_of(lsb)?))
                    });
                let mut part = FourStateValue::splat(*width, FourStateBit::Unknown);
                if let Some(low) = low {
                    let input = self.four_state(*input)?;
                    for offset in 0..*width {
                        let source = i128::from(low) + i128::from(offset);
                        if (0..i128::from(input.width())).contains(&source) {
                            part.set_bit(offset, input.bit(source as u32));
                        }
                    }
                }
                Ok(DigitalScalar::FourState(part))
            }
            CfgValueKind::DigitalPartSelect { input, msb, lsb } => {
                let (input, msb, lsb) = (*input, *msb, *lsb);
                let input = self.four_state(input)?;
                Ok(DigitalScalar::FourState(digital_value::part_select(
                    &input, msb, lsb,
                )))
            }
            CfgValueKind::DigitalConcat { parts } => {
                // The operand list is read straight out of the function, which
                // outlives this call, and gathered into the reused buffer
                // rather than a fresh one. The buffer and the value table are
                // different fields of the scratch, so borrowing them apart is
                // what lets the gather read operands while it fills.
                let function = self.function();
                let DigitalEvalScratch {
                    table, operands, ..
                } = &mut *self.scratch;
                operands.clear();
                let mut failure = None;
                for part in parts {
                    match four_state_in(function, table, *part) {
                        Ok(value) => operands.push(value.into_owned()),
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    }
                }
                let outcome = match failure {
                    Some(error) => Err(error),
                    None => Ok(DigitalScalar::FourState(digital_value::concat(
                        operands.as_slice(),
                    ))),
                };
                operands.clear();
                outcome
            }
            CfgValueKind::DigitalSelect {
                condition,
                then_value,
                else_value,
            } => {
                let (condition, then_value, else_value) = (*condition, *then_value, *else_value);
                let condition = self.four_state(condition)?;
                let then_value = self.four_state(then_value)?;
                let else_value = self.four_state(else_value)?;
                Ok(DigitalScalar::FourState(digital_value::conditional(
                    &condition,
                    &then_value,
                    &else_value,
                )))
            }
            CfgValueKind::DigitalBlockingWrite { target, value } => {
                self.blocking_write(target, *value)
            }
            CfgValueKind::DigitalDriverWrite {
                driver,
                target,
                value,
                enable,
            } => {
                let (driver, value, enable) = (*driver, *value, *enable);
                // One write node for both domains. What the driven net carries
                // is a property of the net, and the plan already recorded it —
                // reading it here is what keeps `assign` one construct rather
                // than two that could drift apart.
                let signal = self.signal(target.signal)?;
                if signal.kind.is_real() {
                    let value = self.real(value)?;
                    self.environment
                        .drive_real_signal(DigitalRealDrive { driver, value });
                    return Ok(DigitalScalar::Effect);
                }
                // Resized here for the same reason a nonblocking update is:
                // section 5.2.1's width belongs to the assignment, and the
                // assignment is here. What the kernel later does with the
                // contribution cannot recover a width it was not given.
                let width = target_width(signal, &target.select)?;
                let Interpreter {
                    function,
                    environment,
                    scratch,
                    ..
                } = self;
                let mut value = four_state_in(function, &scratch.table, value)?.resized(width);
                // A gated driver's enable rides one bit above its data.
                if let Some(enable) = enable {
                    let enable = four_state_in(function, &scratch.table, enable)?.bit(0);
                    value = value.resized(width + 1);
                    value.set_bit(width, enable);
                }
                environment.drive_signal(DigitalDrive {
                    driver,
                    target: target.clone(),
                    value,
                });
                Ok(DigitalScalar::Effect)
            }
            CfgValueKind::DigitalNonblockingWrite {
                target,
                value,
                region,
                wait,
            } => {
                let wait = match wait {
                    Some(wait) => self.capture_wait(wait)?,
                    None => None,
                };
                self.nonblocking_write(target, *value, *region, wait)
            }
            // A block parameter is defined by the edge that entered the block,
            // so reaching it here means nothing bound it.
            CfgValueKind::BlockParameter => Err(DigitalEvalError::UndefinedValue(id)),
            _ => Err(DigitalEvalError::AnalogValueInProcess(id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::cfg::{CfgBlock, CfgInstruction, CfgValue, CfgValueType};
    use super::super::diagnostic::SourceSpanRef;
    use super::super::digital::{DigitalProcessKind, DigitalSignalKind};
    use super::*;
    use crate::four_state::FourStateBit::{
        HighImpedance as Z, One as ONE, Unknown as X, Zero as ZERO,
    };

    /// A store with nothing in it, for the process tests that read no signal.
    struct NoEnvironment;

    impl DigitalEnvironment for NoEnvironment {
        fn read_clock(&self) -> Option<DigitalClock> {
            None
        }
        fn read_signal(&self, _signal: DigitalSignalId) -> Option<FourStateValue> {
            None
        }

        fn write_signal(&mut self, _signal: DigitalSignalId, _value: FourStateValue) {}

        fn defer_update(&mut self, _update: DigitalDeferredUpdate) {}

        fn write_real_signal(&mut self, _signal: DigitalSignalId, _value: f64) {}

        fn read_real_signal(&self, _signal: DigitalSignalId) -> Option<f64> {
            None
        }

        fn read_analog_potential(&self, _probe: DigitalAnalogProbeId) -> Option<f64> {
            None
        }

        fn drive_real_signal(&mut self, _drive: DigitalRealDrive) {}

        fn drive_signal(&mut self, _drive: DigitalDrive) {}
    }

    /// A process that computes a value, suspends, and then reads that value in
    /// the block it resumes into.
    ///
    /// The lowering never emits this — a value that has to survive a suspension
    /// travels as a resume argument, bound to a block parameter — which is the
    /// point: it is the shape the execution contract forbids, built by hand so
    /// the interpreter can be asked what it does with one.
    fn process_reading_across_a_suspension() -> CfgDigitalProcess {
        let bit = CfgValueType::FourState { width: 1 };
        let scalar = |index: usize, kind| CfgValue {
            id: ValueId::from(index),
            value_type: bit,
            kind,
        };
        let values = vec![
            scalar(0, CfgValueKind::FourStateConstant(value("0"))),
            scalar(
                1,
                CfgValueKind::DigitalBitwiseNot {
                    input: ValueId::from(0usize),
                },
            ),
            scalar(
                2,
                CfgValueKind::DigitalBitwiseNot {
                    input: ValueId::from(1usize),
                },
            ),
        ];
        let blocks = vec![
            CfgBlock {
                id: BlockId::from(0usize),
                params: Vec::new(),
                instructions: vec![CfgInstruction {
                    result: ValueId::from(1usize),
                }],
                terminator: CfgTerminator::Wait {
                    wait: DigitalWait::Event(vec![DigitalSensitivityTerm {
                        signal: DigitalSignalId::from(0usize),
                        edge: None,
                    }]),
                    resume: BlockId::from(1usize),
                    resume_args: Vec::new(),
                },
            },
            CfgBlock {
                id: BlockId::from(1usize),
                params: Vec::new(),
                // Reads the value the block before the suspension computed,
                // and nothing bound it as a parameter.
                instructions: vec![CfgInstruction {
                    result: ValueId::from(2usize),
                }],
                terminator: CfgTerminator::Return,
            },
        ];
        CfgDigitalProcess {
            time_scale: Default::default(),
            id: DigitalProcessId::from(0usize),
            kind: DigitalProcessKind::Always,
            function: CfgFunction {
                entry: BlockId::from(0usize),
                blocks,
                values,
                shapes: Vec::new(),
            },
            static_sensitivity: None,
            span: SourceSpanRef {
                source_file_id: 0,
                start: 0,
                end: 0,
            },
            origin: None,
        }
    }

    /// The execution contract, pinned: a `Wait` resumes as a `Jump` into an
    /// *empty* value table, so a value computed before the suspension is
    /// undefined after it.
    ///
    /// It is pinned because the table no longer empties itself by dropping what
    /// it holds — a generation stamp decides what is readable, and the previous
    /// activation's values stay in their slots. A stamp that survived the entry
    /// would let this process run to completion, and a lowering that lost a
    /// block argument would pass here and disagree with every other backend.
    #[test]
    fn a_value_computed_before_a_suspension_is_undefined_after_it() {
        let plan = CanonicalDigitalPlan {
            processes: vec![process_reading_across_a_suspension()],
            ..one_signal_plan(None, 1)
        }
        .seal()
        .unwrap();
        let process = &plan.processes[0];
        let mut environment = NoEnvironment;
        let mut scratch = DigitalEvalScratch::new();

        let outcome = start_in(&plan, process, &mut environment, &mut scratch, None)
            .expect("the process suspends at its first wait");
        let DigitalProcessOutcome::Suspended(suspension) = outcome else {
            panic!("an event wait suspends");
        };

        let (_, state) = suspension.into_parts();
        let error = resume_in(&plan, process, state, &mut environment, &mut scratch, None)
            .expect_err("the resumed block may not read what the suspended one computed");
        assert_eq!(
            error,
            DigitalEvalError::UndefinedValue(ValueId::from(1usize))
        );
    }

    /// The generation is a `u32`, so an interpreter that only ever bumped it
    /// would, after four billion entries, hand a fresh activation a number some
    /// slot already carries and revive that slot. It wraps by clearing every
    /// stamp and restarting at one instead.
    #[test]
    fn a_wrapped_generation_revives_no_slot() {
        let process = process_reading_across_a_suspension();
        let slot = ValueId::from(1usize);
        let mut table = ValueTable::default();

        table.enter(process.function.values.len());
        assert_eq!(table.current, 1);
        table.define(slot, DigitalScalar::Integer(7));
        assert_eq!(table.defined(slot), Some(&DigitalScalar::Integer(7)));

        // Four billion entries later, on the last generation a `u32` counts.
        table.current = u32::MAX;
        table.enter(process.function.values.len());

        // Back to one — and the slot stamped with the *first* generation one is
        // not readable in the second, which is what the reset buys.
        assert_eq!(table.current, 1);
        assert_eq!(table.defined(slot), None);
    }

    fn value(spelling: &str) -> FourStateValue {
        let bits: Vec<FourStateBit> = spelling
            .chars()
            .map(|character| match character {
                '0' => ZERO,
                '1' => ONE,
                'x' => X,
                'z' => Z,
                other => panic!("not a four-state digit: {other}"),
            })
            .collect();
        FourStateValue::from_bits_msb_first(&bits)
    }

    /// The edge table and the section 5.1 truth tables must agree about which
    /// column is which bit, or a reordering of [`FourStateBit`] permutes one and
    /// not the other.
    #[test]
    fn the_edge_table_is_indexed_like_the_truth_tables() {
        for (index, bit) in digital_value::TABLE_ORDER.into_iter().enumerate() {
            assert_eq!(edge_index(bit), index);
        }
    }

    /// All sixteen transitions, against IEEE 1364-2005 table 5-2. Written out
    /// rather than generated: the table is the specification, and a test that
    /// re-derived it would agree with a wrong transcription.
    #[test]
    fn every_transition_classifies_as_the_standard_says() {
        let posedge = Some(DigitalEdge::Posedge);
        let negedge = Some(DigitalEdge::Negedge);

        // Towards 1 is a posedge, including from an ambiguous value.
        assert_eq!(classify_edge(ZERO, ONE), posedge);
        assert_eq!(classify_edge(ZERO, X), posedge);
        assert_eq!(classify_edge(ZERO, Z), posedge);
        assert_eq!(classify_edge(X, ONE), posedge);
        assert_eq!(classify_edge(Z, ONE), posedge);

        // Towards 0 is a negedge, symmetrically.
        assert_eq!(classify_edge(ONE, ZERO), negedge);
        assert_eq!(classify_edge(ONE, X), negedge);
        assert_eq!(classify_edge(ONE, Z), negedge);
        assert_eq!(classify_edge(X, ZERO), negedge);
        assert_eq!(classify_edge(Z, ZERO), negedge);

        // No movement, and movement between two ambiguous values, are neither.
        assert_eq!(classify_edge(ZERO, ZERO), None);
        assert_eq!(classify_edge(ONE, ONE), None);
        assert_eq!(classify_edge(X, X), None);
        assert_eq!(classify_edge(Z, Z), None);
        assert_eq!(classify_edge(X, Z), None);
        assert_eq!(classify_edge(Z, X), None);
    }

    /// An edge on a vector is an edge on its least significant bit, IEEE
    /// 1364-2005 section 9.7.2 — the other bits may do anything.
    #[test]
    fn an_edge_term_watches_the_least_significant_bit() {
        let term = DigitalSensitivityTerm {
            signal: DigitalSignalId::from(0usize),
            edge: Some(DigitalEdge::Posedge),
        };
        assert!(term_is_satisfied(&term, &value("0000"), &value("1111")));
        assert!(term_is_satisfied(&term, &value("1110"), &value("0001")));
        // The LSB did not move, however much the rest of the word did.
        assert!(!term_is_satisfied(&term, &value("0000"), &value("1110")));
    }

    /// A level-sensitive term fires on a change of value and on nothing else,
    /// which is what stops a rewrite of the same value from re-triggering a
    /// combinational process.
    #[test]
    fn a_level_term_fires_on_any_change_and_not_on_a_rewrite() {
        let term = DigitalSensitivityTerm {
            signal: DigitalSignalId::from(0usize),
            edge: None,
        };
        assert!(term_is_satisfied(&term, &value("00"), &value("01")));
        assert!(term_is_satisfied(&term, &value("01"), &value("0x")));
        assert!(term_is_satisfied(&term, &value("0x"), &value("0z")));
        assert!(!term_is_satisfied(&term, &value("01"), &value("01")));
        assert!(!term_is_satisfied(&term, &value("0x"), &value("0x")));
    }

    /// A list only answers for the signal that changed.
    #[test]
    fn a_sensitivity_list_ignores_terms_for_other_signals() {
        let clock = DigitalSignalId::from(0usize);
        let reset = DigitalSignalId::from(1usize);
        let terms = [
            DigitalSensitivityTerm {
                signal: clock,
                edge: Some(DigitalEdge::Posedge),
            },
            DigitalSensitivityTerm {
                signal: reset,
                edge: Some(DigitalEdge::Negedge),
            },
        ];
        assert!(any_term_is_satisfied(
            &terms,
            clock,
            &value("0"),
            &value("1")
        ));
        // A rising edge on the signal the list watches for a falling one.
        assert!(!any_term_is_satisfied(
            &terms,
            reset,
            &value("0"),
            &value("1")
        ));
        assert!(any_term_is_satisfied(
            &terms,
            reset,
            &value("1"),
            &value("0")
        ));
        // A signal no term names.
        assert!(!any_term_is_satisfied(
            &terms,
            DigitalSignalId::from(2usize),
            &value("0"),
            &value("1")
        ));
    }

    /// A plan with one four-state signal declared over `bounds`.
    fn one_signal_plan(bounds: Option<(i64, i64)>, width: u32) -> CanonicalDigitalPlan {
        CanonicalDigitalPlan {
            signals: vec![DigitalSignal {
                local: None,
                initial_value: None,
                id: DigitalSignalId::from(0usize),
                name: "q".into(),
                kind: DigitalSignalKind::FourState,
                nettype: false,
                width,
                bounds,
                signed: false,
                integer: false,
                procedurally_assignable: true,
                event: false,
                span: SourceSpanRef {
                    source_file_id: 0,
                    start: 0,
                    end: 0,
                },
                origin: None,
            }],
            ..CanonicalDigitalPlan::default()
        }
    }

    /// One signal's value, the smallest environment `apply_write` needs.
    struct OneSignal(FourStateValue);

    impl DigitalEnvironment for OneSignal {
        fn read_clock(&self) -> Option<DigitalClock> {
            None
        }
        fn read_signal(&self, _signal: DigitalSignalId) -> Option<FourStateValue> {
            Some(self.0.clone())
        }

        fn write_signal(&mut self, _signal: DigitalSignalId, value: FourStateValue) {
            self.0 = value;
        }

        fn defer_update(&mut self, _update: DigitalDeferredUpdate) {}

        fn write_real_signal(&mut self, _signal: DigitalSignalId, _value: f64) {}

        fn read_real_signal(&self, _signal: DigitalSignalId) -> Option<f64> {
            None
        }

        fn read_analog_potential(&self, _probe: DigitalAnalogProbeId) -> Option<f64> {
            None
        }

        fn drive_real_signal(&mut self, _drive: DigitalRealDrive) {}

        fn drive_signal(&mut self, _drive: DigitalDrive) {}
    }

    fn write(
        plan: &CanonicalDigitalPlan,
        start: &str,
        select: DigitalWriteSelect,
        written: &str,
    ) -> String {
        let mut environment = OneSignal(value(start));
        apply_write(
            plan,
            &mut environment,
            &DigitalWriteTarget {
                signal: DigitalSignalId::from(0usize),
                select,
            },
            &value(written),
        )
        .expect("the signal is declared");
        environment.0.spelling()
    }

    /// A partial write lands on the bit the declaration *names*, IEEE
    /// 1364-2005 section 4.3.1 read together with section 5.2.1.
    ///
    /// `reg [7:4] q` is four bits called 7, 6, 5 and 4. Before this rule
    /// existed, `q[7] = 1` wrote position 7 of a four-bit value and did
    /// nothing at all, and `q[4] = 1` wrote position 4 and did nothing
    /// either — a whole declaration whose every bit was unwritable.
    #[test]
    fn a_partial_write_lands_on_the_bit_the_declaration_names() {
        let high = one_signal_plan(Some((7, 4)), 4);
        assert_eq!(
            write(&high, "0000", DigitalWriteSelect::Bit(7), "1"),
            "1000"
        );
        assert_eq!(
            write(&high, "0000", DigitalWriteSelect::Bit(4), "1"),
            "0001"
        );
        assert_eq!(
            write(
                &high,
                "0000",
                DigitalWriteSelect::Part { msb: 6, lsb: 5 },
                "11"
            ),
            "0110"
        );

        // Ascending, where the *left* bound is still the most significant bit.
        let ascending = one_signal_plan(Some((4, 7)), 4);
        assert_eq!(
            write(&ascending, "0000", DigitalWriteSelect::Bit(4), "1"),
            "1000"
        );
        assert_eq!(
            write(&ascending, "0000", DigitalWriteSelect::Bit(7), "1"),
            "0001"
        );
        assert_eq!(
            write(
                &ascending,
                "0000",
                DigitalWriteSelect::Part { msb: 5, lsb: 6 },
                "11"
            ),
            "0110"
        );

        // A range anchored at zero is the identity, in both directions.
        let descending = one_signal_plan(Some((3, 0)), 4);
        assert_eq!(
            write(&descending, "0000", DigitalWriteSelect::Bit(3), "1"),
            "1000"
        );
        let zero_ascending = one_signal_plan(Some((0, 3)), 4);
        assert_eq!(
            write(&zero_ascending, "0000", DigitalWriteSelect::Bit(0), "1"),
            "1000"
        );

        // A one-bit vector, and a scalar with no range at all.
        let single = one_signal_plan(Some((3, 3)), 1);
        assert_eq!(write(&single, "0", DigitalWriteSelect::Bit(3), "1"), "1");
        let scalar = one_signal_plan(None, 1);
        assert_eq!(write(&scalar, "0", DigitalWriteSelect::Bit(0), "1"), "1");
    }

    /// A write to a bit the declaration does not name changes nothing, and a
    /// part select that only partly overlaps writes only the bits it names.
    ///
    /// Section 5.2.1's rule for an out-of-range left-hand side. The front end
    /// refuses a constant select outside the declared bounds before it ever
    /// reaches here, so this is what the kernel does with a plan that was not
    /// built by that front end — and it is the reason the position map is an
    /// affine one rather than an absolute distance, which would have folded
    /// `q[3]` of a `[7:4]` reg onto `q[5]`.
    #[test]
    fn a_write_outside_the_declared_range_changes_nothing() {
        let high = one_signal_plan(Some((7, 4)), 4);
        assert_eq!(
            write(&high, "0000", DigitalWriteSelect::Bit(3), "1"),
            "0000"
        );
        assert_eq!(
            write(&high, "0000", DigitalWriteSelect::Bit(8), "1"),
            "0000"
        );

        // `q[5:2]`: two named bits and two that are not, so the value's top
        // half lands at positions 1 and 0 and its bottom half is dropped.
        assert_eq!(
            write(
                &high,
                "0000",
                DigitalWriteSelect::Part { msb: 5, lsb: 2 },
                "1100"
            ),
            "0011"
        );
    }
}
