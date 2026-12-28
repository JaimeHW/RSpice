//! The CFG route's model plan, and the plan production compiles.
//!
//! [`build_model_plan_with_canonical_ir`] lowers every value entry from MIR's
//! flat postfix stream. This is the second constructor: the same
//! [`NativeModelPlan`], with `stamp_values`, `jacobians`, `reactive_jacobians`,
//! `noise_psd` and `noise_exponents` lowered instead from the canonical CFG
//! through [`lower_cfg_function_with_columns`] and [`scalarize_lanes`], adopted as
//! [`PlanProgram::Blocks`].
//!
//! # The plan has an assignment pass of its own
//!
//! Every `stamp_values`, `jacobians` and `reactive_jacobians` entry used to be
//! its own pruned dependence cone of one function, and the cones overlapped
//! almost completely: Σ cone / union ran from 24 on asmesd to 383 on asmhemt,
//! and the fused stamp kernel inlined every one of them a second time.
//! bsimcmg_va compiled to 417 MB against the postfix route's 4.8 MB — past the
//! image limit, which is raised *after* the whole-module fallback point, so it
//! was a model production could not construct.
//!
//! So the builder gathers every entry of every stamp first — and, since
//! W-F13a, every noise magnitude with them — builds one [`CfgPrelude`] over
//! them, one prune, one lowering, one slot per distinct output value, and each
//! entry becomes the single `LoadPreludeSlot` that reads what the prelude
//! published. The plan carries it as [`NativeModelPlan::prelude`] and every
//! backend runs it once per evaluation, after the assignment pass whose
//! variables it reads and before the first entry that reads one of its slots.
//!
//! Two classes keep their own cone. A value that reads a contribution current
//! is ordered against the residuals before it and the prelude runs before all
//! of them ([`LiveCurrentTaint`]); and a noise magnitude the shipped route
//! evaluates unconditionally *under a guard* is a number the evaluation may not
//! compute at all, so no slot can hold it ([`NoiseMagnitudePlan`]). Those lower
//! from the primal body and from one hoisted straight-line copy of it.
//!
//! [`build_default_model_plan`] is what x64, AArch64 and the WASM JIT all call,
//! and it builds **this** plan: the CFG form of a module's residual, Jacobian,
//! reactive-Jacobian and noise entries, every other field postfix, and the
//! shipped postfix plan entire for a module the CFG route refuses.
//! [`build_model_plan_with_canonical_ir`] is no longer a route production
//! selects; it is that fallback, and the reference side of
//! [`crate::native::cfg_mir_census`].
//!
//! There is no route switch and no noise scope. Each was a constant read at one
//! call site while the evidence was being taken, and once production takes the
//! CFG plan entire a two-armed selector has one arm nothing constructs. See
//! [`build_default_model_plan`] for the evidence the flip stands on.
//!
//! # What stays postfix, and why that is not a half measure
//!
//! Parameter defaults and static topology setup retain their MIR lowering.
//! Models with procedural event state publish their named variables from the
//! source-ordered canonical body, seeded from immutable evaluation inputs.
//! They require eager readback because replaying an event after acceptance
//! would produce a different value. Other models retain only assignments the
//! plan actually reads and compute ordinary readbacks on demand. A refused
//! canonical body rebuilds the complete postfix plan, including its tasks.
//!
//! # Noise takes the CFG route too, and here is what it took
//!
//! Production used to ask for the postfix magnitudes. The censuses named two
//! counts against taking the CFG's; both are closed, which is W-F13a.
//!
//! **It computed a wrong number for one class, and no longer does.** A noise
//! magnitude that reads a *contribution current* —
//! `white_noise(abs(I(p, n)) * 4.0, "shot")` — read zero through the CFG, so
//! the source was dropped before it reached the analysis and the small-signal
//! result was silently missing a term. This is the class W-F5 closed for
//! residuals and Jacobians —
//! [`CfgValueKind::ContributedCurrent`](crate::canonical_ir::CfgValueKind)
//! naming the probe canonically and [`CfgRuntimeBindings`] translating it back
//! to the shipped route's storage — reaching an entry that class never covered,
//! and the reason it did not cover it was not the hoist. The leaf was never
//! built: `frozen_contributed_flow` names a probe against a contribution the
//! walk has *completed*, and a magnitude written inside the contribution to its
//! own branch is lowered before that happens, so the probe fell back to the
//! running sum, which is the entry block's seeded zero. A noise magnitude has
//! no "yet" — the consumer runs the whole body and caches every contribution's
//! current before evaluating one — so inside a magnitude the probe now names
//! the branch's last contribution whatever the walk has reached.
//! `CfgLowerer::noise_magnitude` is that rule,
//! [`a_noise_magnitude_over_a_contribution_current_reads_the_shipped_routes_storage`]
//! is the pin, and `try_noise_sources_evaluates_current_probe_psd` in
//! `tests/device_eval.rs` is the same claim end to end.
//!
//! **It cost, and the cost was the per-magnitude cone.** "Noise is tens of
//! entries, not thousands, so it was never part of the explosion" was a count
//! of entries; those tens were cones over the deepest part of a compact
//! model's body, and on `hicumL2va` and `bsimcmg_va` they were most of the
//! image. A timing census measured them at 1.14, 1.65, 1.67
//! and 1.30 times the shipped plan's evaluation on `asmesd`, `vbic13_4t`,
//! `hicumL2va` and `bsimcmg_va` where the route alone cost 1.00, 1.05, 0.95 and
//! 0.97, and they took `hicumL2va`'s image from 1.27 MB to 3.08 and
//! `bsimcmg_va`'s from 5.62 to 9.81.
//!
//! The magnitudes are prelude slots now, on the rule [`NoiseMagnitudePlan`]
//! states, and the same census reads 1.117, 1.089, 0.972, 0.887 and 0.876
//! against the shipped plan on the five, with `hicumL2va` at 1.2679 MB and
//! `bsimcmg_va` at 5.666. Read against the route alone rather than against the
//! shipped plan — which the census could still do while it built all three —
//! that is 1.075, 1.022, 0.946, 0.973 and 0.978: the cone cost is gone on the
//! four large models and `asmesd`, the smallest, keeps 7.5 per cent of it.
//!
//! What that 7.5 per cent is *not* is the cone: `asmesd` publishes all seven of
//! its magnitudes, and doing so grows its prelude from 2517 union instructions
//! to 2548 and its slots from 181 to 188 — 1.2 per cent, the same order as
//! `vbic13_4t` (1.2), `hicumL2va` (0.3), `bsimcmg_va` (2.9) and `asmhemt` (0.1),
//! which is the whole of what an evaluation reading no noise now pays. What is
//! left is a residual on a six-microsecond evaluation, and the plan that could
//! attribute it — the route with postfix noise — is the one this flip deleted.
//! So the number above is a reading and not a bound, which is why it is written
//! out per model rather than summarized.
//!
//! What is *not* left is a choice: both counts that stood against the CFG
//! magnitudes are answered, and a scope selecting between them would have one
//! arm nothing but a census constructs.
//!
//! ## What the gap was, and what it actually is
//!
//! This module used to say the two routes held different quantities because a
//! *grouped* noise process folds its routing amplitude into the injection
//! instead of into the PSD. That is not the difference, and the corpus says so
//! twice over. `noise_process_schema` is written as `1` by every compiler this
//! crate has — `tests/support` states it outright — so "thirty-four of
//! forty-three carry schema 1" was counting the modules that have any noise
//! source at all, not a grouping. And `crate::native::cfg_noise_pins` compiles
//! one module carrying each shape and reads both routes at one bias: a plain
//! white source, one scaled by a factor, a flicker exponent and a process
//! routed into two equations agree **bit for bit**. The amplitude was never the
//! problem.
//!
//! The difference is the **activation guard**. A `CfgNoiseProcess`'s `psd` and
//! `exponent` are read at the exit block, so a source the body did not reach
//! reads back the zero its variables were seeded with; the shipped
//! `psd_program` is the magnitude expression and the runtime evaluates it
//! unconditionally. `angelov`'s `flicker_noise(NoisePwrG, 2, "gate")` sits
//! under `case (Noimod) 1:` with `Noimod` defaulting to `0`, which is why its
//! `noise_exponents[9]` read 2.0 through MIR and 0.0 through the CFG.
//! `bsimsoi_va`'s `noise_psd[1]` is the same shape.
//!
//! ## What closes it, and what is left
//!
//! The lowering now publishes each magnitude twice — merged at the exit, and as
//! the site itself computed it — and this builder takes whichever one the
//! shipped plan holds, read off the shipped program rather than guessed. On
//! `angelov` and `angelov_gan` that makes every noise entry read the same
//! double on both routes, thirty comparisons that were not exact before.
//!
//! What it does not close is the magnitude whose operands reach the shipped
//! program through a *variable* assigned outside the guard the source sits
//! under: `bsimsoi_va`'s `noise_psd[1]` is the case, and [`NoiseMagnitude`]
//! names what closing it needs. The census asserts that class rather than
//! measuring it, which is the part that matters for the flip.
//!
//! # All or nothing, per module
//!
//! Every refusal is per *module*, never per entry. A plan that took the CFG
//! form for the entries it could lower and the postfix form for the rest would
//! be a third thing neither census measured, and its evidence would say nothing
//! about either route. So a construct the CFG route will not lower, a shipped
//! Jacobian column the derivative pass numbers differently, or a shipped noise
//! source with no CFG process all refuse the whole module by name — see
//! [`CfgPlanRefusal`] for the list.
//!
//! What is *not* a refusal is a noise magnitude whose site value could not be
//! hoisted out of its guard. That entry keeps the exit read — the quantity this
//! route has always lowered — and is counted
//! ([`CfgPlanReport::noise_guarded_reads`]) for the census to hold to its
//! weaker criterion. Refusing it instead would take a module's residual and
//! Jacobian entries down over one noise entry nothing has shown to be wrong.
//!
//! # The fallback is loud
//!
//! A refused module still compiles: [`build_default_model_plan`] returns the
//! postfix plan for it, which is the plan every backend shipped before the flip,
//! so a refusal costs accuracy nowhere and coverage nothing. What it must not do
//! is happen quietly — a module that stops taking the CFG route because a pass
//! regressed would otherwise look exactly like one that never took it. So the
//! refusal goes to the same `[JIT]` seam a failed native compile uses, naming
//! the module and the refusal class, and [`build_default_model_plan_reported`]
//! hands it back so a test can pin it. Running the estate therefore censuses the
//! fallback by class, and across the shipped forty-three it names two modules:
//! `mvsg_cmc` and the `BSIM_SOI_100.1.1` `bsimsoi`, the W-D
//! `Ddt`-under-condition class. They are also the only two whose machine code
//! [`crate::native::code_identity`] measures unmoved across the flip, which is
//! the same fact read from the other end.
//!
//! # The one place a program is built rather than lowered
//!
//! The shipped planner decides Jacobian sparsity with a conservative structural
//! reachability mask and then drops whatever its simplifier folds to a literal
//! zero. Liveness on the CFG is exact, so it drops entries the shipped planner
//! keeps: the shipped plan carries a program that always returns zero and the
//! CFG route carries no value at all. The plan shape is the shipped one — a
//! backend indexes `jacobians[stamp][entry]` positionally — so those entries
//! need a program, and the program the CFG route's own analysis implies is the
//! constant zero. They are counted ([`CfgPlanReport::structural_zeros`]) and the
//! census checks each one against what the shipped entry actually evaluates to,
//! because "the shipped program is identically zero" is a claim about the
//! corpus and not a theorem.

use std::collections::{HashMap, HashSet};

use super::cfg_lanes::scalarize_lanes;
use super::cfg_prelude::{CfgPrelude, LiveCurrentTaint, VariablePublications, slot_read_program};
use super::cfg_program::{
    CfgRuntimeBindings, PeriodicColumns, UNTAGGED_PERIODIC_DERIVATIVE,
    lower_cfg_function_with_columns,
};
use super::expr::NativeOp;
use super::model_plan::{NativeModelPlan, NativePrelude};
use super::plan_builder::{
    build_model_plan_with_canonical_ir, build_model_plan_with_canonical_ir_for_cfg,
    canonical_branch_unknown_runtime_map,
};
use super::plan_program::{BlockProgram, PlanProgram, PlanProgramRef};
use super::ssa::{BlockId, BuilderTerminator, Program, ProgramBuilder, ValueType};
use super::{JitError, JitResult};
use crate::canonical_ir::cfg_lower::CfgModel;
use crate::canonical_ir::cfg_lower::CfgNoiseProcess;
use crate::canonical_ir::charge::integrate_row_charges;
use crate::canonical_ir::charge::stored_charges;
use crate::canonical_ir::state::{CanonicalStateOperator, CanonicalStateSite};
use crate::canonical_ir::{
    AdSeed, CanonicalIrArtifact, CfgBinaryOp, CfgBlock, CfgFunction, CfgInstruction,
    CfgStateAllocation, CfgTerminator, CfgValue, CfgValueKind, CfgValueType, MirModel, ValueId,
    ad::differentiate_with_probe,
};
use crate::codegen::state_renumbering::StateSlotMapping;
use crate::codegen::{ColumnAxis, CompiledModel};

/// Why the CFG route cannot build a plan for a module.
///
/// Named rather than a string so the census can tabulate refusals by class and
/// a reader can tell "this construct is not lowered yet" from "these two routes
/// disagree about what the model is".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CfgPlanRefusal {
    /// The shipped postfix plan, which this one is built on top of, refused the
    /// module. Nothing about the CFG route is implicated.
    ShippedPlan,
    /// The HIR body does not lower to a CFG at all.
    CfgLowering,
    /// The CFG's analog-operator sites cannot be resolved onto the runtime's
    /// state records. This is where [`crate::canonical_ir::HirExecutedCorrespondence`]
    /// refuses a site it does not cover — a `case` arm's condition, a prologue
    /// statement, a named block's local initializer.
    StateAllocation,
    /// The derivative pass refused the body.
    Differentiate,
    /// The lane scalarizer refused the differentiated body.
    Scalarize,
    /// A value the plan needs has no scalar after lane scalarization.
    NoScalar,
    /// [`lower_cfg_function_with_columns`] refused an entry: the W-C refusal classes.
    Lowering,
    /// The shipped model and the CFG disagree about how many equations the
    /// module has, so no entry can be paired with the residual it belongs to.
    EquationsUnpaired,
    /// A shipped Jacobian column names a lane outside the derivative pass's
    /// seed list, so the two routes number the unknowns differently.
    LaneUnmapped,
    /// A stamp has reactive Jacobian entries but the CFG route found no stored
    /// charge for its equation.
    ChargeMissing,
    /// A shipped noise source has no CFG process with its id.
    NoiseUnpaired,
    /// The module's noise sources are the ungrouped schema, whose shipped
    /// magnitude is a different quantity from the CFG's.
    ///
    /// A `CfgNoiseProcess` publishes the *raw* magnitude — the routing
    /// amplitude a source was scaled by belongs to the grouped complex
    /// injection and is not folded into the power. That is what a
    /// `noise_process_schema >= 1` model's shipped `psd_program` holds too, and
    /// `crate::native::cfg_noise_pins` reads the two bit for bit on a scaled
    /// source. A schema-0 model is the deserialized pre-grouped artifact
    /// [`crate::device`] still serves, and there the shipped program folds the
    /// amplitude *squared* into the power, so the two are not the same number.
    ///
    /// Every compiler this crate has writes schema 1, so nothing the estate
    /// compiles reaches this; a legacy artifact takes the postfix plan whole
    /// rather than a plan whose noise means something else.
    NoiseUngrouped,
    /// A block program addresses a state slot the module's
    /// [`StateSlotMapping`] never allocated.
    SlotUnclaimed,
    /// The prelude's union cone reads a contribution current the evaluation
    /// publishes after the prelude runs.
    ///
    /// The one refusal that does *not* take the module down: the plan is built
    /// without a prelude and every entry keeps the cone it has always had, so
    /// this is a size refusal rather than a correctness one. It reaches the
    /// caller only through [`CfgPrelude::build_with_variables`]; the plan builder catches it
    /// by class and records it in [`CfgPlanReport::prelude_live_current`].
    ///
    /// A value read through a `ContributedCurrent` leaf is normally kept off the
    /// prelude entry by entry ([`LiveCurrentTaint`]). What this names is the
    /// case that cannot be: a *branch condition* on the union's own path reads
    /// one, and a cone carries every condition of every surviving block.
    PreludeLiveCurrent,
    /// A routed model's contributions integrate their own charges, and this
    /// CFG finds them on other contributions than the bytecode did, so its
    /// lanes and the bytecode's would not be the same records.
    RowChargesUnpaired,
}

impl CfgPlanRefusal {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ShippedPlan => "shipped-plan",
            Self::CfgLowering => "cfg-lowering",
            Self::StateAllocation => "state-allocation",
            Self::Differentiate => "differentiate",
            Self::Scalarize => "scalarize",
            Self::NoScalar => "no-scalar",
            Self::Lowering => "lowering",
            Self::EquationsUnpaired => "equations-unpaired",
            Self::LaneUnmapped => "lane-unmapped",
            Self::ChargeMissing => "charge-missing",
            Self::NoiseUnpaired => "noise-unpaired",
            Self::NoiseUngrouped => "noise-ungrouped",
            Self::SlotUnclaimed => "slot-unclaimed",
            Self::PreludeLiveCurrent => "prelude-live-current",
            Self::RowChargesUnpaired => "row-charges-unpaired",
        }
    }
}

/// A module the CFG route will not build a plan for, with the detail the
/// refusing pass gave.
#[derive(Debug, Clone)]
pub(crate) struct CfgPlanRefused {
    pub(crate) module: String,
    pub(crate) class: CfgPlanRefusal,
    pub(crate) detail: String,
}

impl std::fmt::Display for CfgPlanRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the CFG route refuses {}: {}: {}",
            self.module,
            self.class.name(),
            self.detail
        )
    }
}

impl From<CfgPlanRefused> for JitError {
    fn from(refused: CfgPlanRefused) -> Self {
        Self::unsupported_native_coverage(
            refused.module.clone(),
            format!(
                "CFG-built plan, {}: {}",
                refused.class.name(),
                refused.detail
            ),
        )
    }
}

/// What the CFG route did for one module, in the terms the flip is judged on.
#[derive(Debug, Clone, Default)]
pub(crate) struct CfgPlanReport {
    pub(crate) stamp_values: usize,
    pub(crate) jacobians: usize,
    pub(crate) reactive_jacobians: usize,
    pub(crate) noise_values: usize,
    /// Noise magnitudes the prelude publishes, which are one `LoadPreludeSlot`
    /// each. See [`NoiseMagnitudePlan`] for what admits one.
    pub(crate) noise_prelude_slots: usize,
    /// Noise magnitudes taken at their own site rather than at the exit block,
    /// so that they hold the unconditional quantity the shipped route holds.
    ///
    /// Since the prelude, this counts the site values it could not take, for
    /// either of the two reasons a slot cannot hold one. The first is the class
    /// [`NoiseMagnitudePlan`] names: a site value under a guard, where the two
    /// quantities genuinely differ. The second is the one every entry of every
    /// kind is subject to — the value reads a contribution current the
    /// evaluation publishes after the prelude runs ([`LiveCurrentTaint`]) — and
    /// it is reachable here rather than theoretical, because
    /// `white_noise(abs(I(p, n)) * 4.0, "shot")` is the shot-noise idiom and its
    /// magnitude is exactly such a value. An entry in that class is unguarded,
    /// so it is *publishable* and still not published;
    /// [`a_noise_magnitude_over_a_contribution_current_reads_the_shipped_routes_storage`]
    /// is the module it is pinned on.
    ///
    /// See [`NoiseMagnitude`] and [`NoiseMagnitudePlan`].
    pub(crate) noise_hoisted: usize,
    /// Noise magnitudes lowered from the exit read while the source is under a
    /// guard — the class where the two routes can still hold different numbers.
    ///
    /// It is not "different by design": where the shipped magnitude is a
    /// `LoadVariable`, the slot the guarded noise assignment pass wrote holds
    /// the same zero the exit read does, and the two agree. What this names is
    /// the entries where that is not established by construction, and it is
    /// what the census asserts the weaker of its two noise criteria on. Keyed
    /// like [`Self::structural_zeros`], so the census names each one.
    pub(crate) noise_guarded_reads: Vec<CfgPlanEntry>,
    /// Shipped Jacobian and reactive-Jacobian entries the CFG route's liveness
    /// found no value for, given the constant zero its analysis implies. Keyed
    /// so the census can name each one it checks.
    pub(crate) structural_zeros: Vec<CfgPlanEntry>,
    /// Noise magnitudes that only lowered after the derivative pass resolved a
    /// `ddx` inside them — the shipped emitter's own two-pass rule, kept.
    pub(crate) noise_from_differentiated: usize,
    /// Instructions in the largest block entry the plan *lowered as a cone*,
    /// with its identity.
    ///
    /// Since the prelude, that is a small population: every entry the prelude
    /// publishes is one instruction, so what this measures is the entries
    /// [`Self::live_current_entries`] counts and the magnitudes
    /// [`Self::noise_hoisted`] does. `None` on a module where the prelude covers
    /// every one of them, which since W-F13a includes the noise entries — a
    /// module with noise sources no longer reaches this by declining to lower
    /// them.
    pub(crate) largest_entry: Option<(CfgPlanEntry, usize)>,
    /// `f64` slots the plan's prelude publishes, one per distinct entry output.
    pub(crate) prelude_slots: usize,
    /// Instructions in the prelude, which is the numerator the size census
    /// used to spend once per entry.
    pub(crate) prelude_instructions: usize,
    /// Entries kept out of the prelude because their value reads a contribution
    /// current the evaluation publishes after the prelude runs. Each keeps its
    /// own cone; see [`LiveCurrentTaint`].
    pub(crate) live_current_entries: usize,
    /// Whether a branch condition reads one anywhere in the function. On its
    /// own this decides nothing — see [`LiveCurrentTaint`].
    pub(crate) live_current_control_flow: bool,
    /// Why the prelude was dropped, when one could not be built.
    ///
    /// Every entry then keeps its own cone, which is the plan this route built
    /// before there was a prelude — a size regression for that module and
    /// nothing more. `None` means either that a prelude was built or that the
    /// module had no publishable entry to build one from.
    pub(crate) prelude_refused: Option<CfgPlanRefusal>,
    /// `ddx` results the source-evaluation prelude computes only for the
    /// operating-point report, and so evaluates without failing the trial on
    /// a non-finite operand; see [`release_report_only_derivative_checks`].
    pub(crate) report_only_derivatives: usize,
}

/// One value entry's position in the plan, for a message that names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CfgPlanEntry {
    StampValue(usize),
    Jacobian(usize, usize),
    ReactiveJacobian(usize, usize),
    NoisePsd(usize),
    NoiseExponent(usize),
}

impl std::fmt::Display for CfgPlanEntry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StampValue(stamp) => write!(formatter, "stamp_values[{stamp}]"),
            Self::Jacobian(stamp, entry) => write!(formatter, "jacobians[{stamp}][{entry}]"),
            Self::ReactiveJacobian(stamp, entry) => {
                write!(formatter, "reactive_jacobians[{stamp}][{entry}]")
            }
            Self::NoisePsd(source) => write!(formatter, "noise_psd[{source}]"),
            Self::NoiseExponent(source) => write!(formatter, "noise_exponents[{source}]"),
        }
    }
}

/// A CFG-built plan and the figures it reports about itself.
#[derive(Debug)]
pub(crate) struct CfgModelPlan {
    pub(crate) plan: NativeModelPlan,
    /// Read by the CFG-versus-MIR census, which is what the figures are for.
    /// [`build_default_model_plan`] takes the plan and drops this.
    ///
    /// Every reader is a test compiled with the `native` feature — this file's
    /// own and the censuses in [`crate::native`] — so the field is carried
    /// under exactly that cfg. It used to be carried always and excused by
    /// `cfg_attr(not(test), allow(dead_code))`, which names the wrong set: a
    /// `wasm-jit` build has no reader in *either* half, and `--all-targets`
    /// compiles the `test` half, where the excuse did not apply.
    #[cfg(all(test, feature = "native"))]
    pub(crate) report: CfgPlanReport,
}

/// Which derivative lane a shipped Jacobian column stands for.
///
/// A node column is its own lane, which is the inverse of the seed-list
/// construction below and the same arithmetic the generated backend's `emit_row`
/// performs when it splits a lane index back into a node column and a branch
/// column. A *branch* column is not, and that is what this type exists for.
///
/// # Why a branch column is not `node_count + ordinal`
///
/// MIR mints one branch-current unknown per potential or indirect **equation**
/// (`collect_branch_unknowns`), so a branch contributed to more than once
/// carries more than one. Angelov writes its optional gate resistance as five
/// contributions to `V(g,gi)` — the resistance, the inductance, the thermal
/// noise, the inductance again in the `Rg == 0` arm, and the short in the arm
/// where both are zero — and MIR gives that one branch unknowns 5 through 9.
///
/// The solver does not work that way: a branch has one flow, so the shipped
/// route gives the whole branch a single `branch_sources` entry and
/// [`ColumnAxis::Branch`] numbers *those*. The CFG route agrees with the solver
/// — `CfgLowerer::branch_unknown` reads a branch's flow as the first
/// MIR unknown on it — so the derivative row is populated at that leader's lane
/// and nowhere else on the branch.
///
/// Adding `node_count` to a shipped branch ordinal therefore names the right
/// lane only while no branch is contributed to twice, and names *a different
/// branch's* unknown as soon as one is. Angelov measured it: stamp 29 is the
/// first equation of `V(si,sii)`, whose solver column is 6, and lane
/// `16 + 6 = 22` is MIR unknown 6 — one of the five on `V(g,gi)`. The residual
/// has no derivative there, so the entry was taken for a structural zero and
/// lowered to constant zero while the shipped route stamped `Rs_T` = 0.05 into
/// the matrix.
pub(crate) struct ShippedColumnLanes {
    /// Indexed by the shipped route's branch ordinal: the lane of the MIR
    /// branch unknown whose flow that solver column is, or `None` for an
    /// ordinal no MIR unknown claims.
    branch_lanes: Vec<Option<usize>>,
}

impl ShippedColumnLanes {
    /// Built from the same branch identity matching the runtime binding uses, so the
    /// two agree about which solver branch an unknown belongs to by
    /// construction rather than by a second rule that could drift.
    ///
    /// The leader is the first MIR unknown on the branch, in MIR order, which
    /// is the one `branch_unknown` picks. An `inverted` leader would
    /// mean the solver source runs against the equation that minted it; the
    /// derivative would then need a sign the lane cannot carry, so no lane is
    /// recorded and the module is refused rather than lowered with a flipped
    /// column.
    pub(crate) fn build(model: &CompiledModel, mir: &MirModel) -> JitResult<Self> {
        let mut branch_lanes = vec![None; model.branch_sources.len()];
        for (index, mapping) in canonical_branch_unknown_runtime_map(model, mir)?
            .into_iter()
            .enumerate()
        {
            if mapping.inverted {
                continue;
            }
            if let Some(slot) = branch_lanes.get_mut(mapping.runtime_index) {
                slot.get_or_insert(mir.nodes.len() + index);
            }
        }
        Ok(Self { branch_lanes })
    }

    /// `None` for a branch column no MIR unknown leads, which the plan builder
    /// refuses on and the sparsity censuses drop: a column with no lane is a
    /// position neither route can hold.
    pub(crate) fn lane(&self, axis: &ColumnAxis) -> Option<usize> {
        match axis {
            ColumnAxis::Node(node) => Some(*node),
            ColumnAxis::Branch(branch) => self.branch_lanes.get(*branch).copied().flatten(),
        }
    }
}

/// The seed list, in the order every consumer of the derivative pass already
/// uses: node potentials, then branch unknowns, then the limiter correction if
/// the model limits at all.
///
/// Read off the generated-Rust backend rather than invented here, because it is
/// the one shipped consumer of CFG-level AD and the lane index means "unknown
/// number n" only if both agree. Its own words for putting the correction last:
/// "a model without `$limit` carries no lane for it and every other lane index
/// still means 'unknown number n'".
pub(crate) fn derivative_seeds(cfg: &CfgModel, mir: &MirModel) -> (Vec<AdSeed>, Option<usize>) {
    let limits = cfg
        .function
        .values
        .iter()
        .any(|value| matches!(value.kind, CfgValueKind::Limit { .. }));
    let seeds: Vec<AdSeed> = (0..mir.nodes.len())
        .map(|index| AdSeed::NodePotential(index.into()))
        .chain((0..mir.branch_unknowns.len()).map(|index| AdSeed::BranchUnknownFlow(index.into())))
        .chain(limits.then_some(AdSeed::LimiterCorrection))
        .collect();
    let correction = limits.then(|| seeds.len() - 1);
    (seeds, correction)
}

/// Which of a noise process's two magnitudes the plan entry holds.
///
/// # The measurement this exists for
///
/// A `CfgNoiseProcess` publishes each magnitude twice: read at the exit block,
/// where the control flow that reached the source has been merged into it, and
/// as [`CfgNoiseProcessSite`](crate::canonical_ir::cfg_lower::CfgNoiseProcessSite)
/// — the value the site itself computed, with no merge.
///
/// The shipped plan holds neither one consistently, and that is not a reading
/// of the code but of the corpus. `crate::native::cfg_noise_pins` compiles one
/// module carrying each shape and reads both routes at one bias: an unguarded
/// white source, one scaled by a factor, a flicker exponent, and a process
/// routed into two equations all agree *bit for bit* between the two routes
/// today. Only a source under a guard disagrees, and there the shipped
/// behaviour splits:
///
/// * where the front end wrote the magnitude operand inline — a literal, a
///   parameter expression — the shipped `psd_program` is that expression and
///   the runtime evaluates it **unconditionally**. `angelov`'s `flicker_noise(
///   NoisePwrG, 2, "gate")` sits under `case (Noimod) 1:` with `Noimod`
///   defaulting to 0, and its shipped exponent still reads 2.0 while the exit
///   read is the seeded zero. The site value is the quantity to take.
/// * where the operand reaches the program through a variable, the shipped
///   magnitude is that *slot*, filled by the noise assignment pass — and the
///   CFG route recomputes a variable inline from the definition reaching the
///   read, which is a different thing under a guard. Hoisting there would put a
///   recomputed value against a slot read and disagree in the other direction,
///   so the exit read is taken instead.
///
/// So the shipped route is not self-consistent about the guard: whether it
/// applies is decided by whether a variable happened to carry the operand. This
/// reads that decision off the shipped program itself, which is the only place
/// it is recorded, rather than guessing it from the source.
///
/// # What is left, named
///
/// Taking the exit read for the variable-carried case is a *conservative*
/// choice and not a proof that the two agree there. It is exact when the
/// variable is assigned inside the same guard — the slot then holds the zero
/// the exit read holds — and `bsimsoi_va` is the case where it is not:
/// `noise_psd[1]`'s operands are assigned outside the guard the source sits
/// under, so the shipped program evaluates them to `7.19e-28` while the exit
/// read is the seeded zero. Its cfg-mir line says `noise_hoisted=0
/// guarded_reads=10`.
///
/// Closing that needs the CFG's noise cone to read a variable as the runtime
/// *slot* rather than as its reaching definition — the `frozen_event_state`
/// split generalized from event-controlled variables to every variable a noise
/// magnitude reads — which is a new `CfgValueKind` and a rule for it in the
/// derivative pass, the interpreter and the block lowering. Until then the
/// census holds the class to its second criterion, which is what makes the
/// difference harmless rather than merely unmeasured: see `check_guarded_noise`
/// in [`crate::native::cfg_mir_census`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoiseMagnitude {
    /// The value the site computed, evaluated unconditionally.
    Site,
    /// The value read at the exit block, with the activation guard folded in.
    Exit,
}

/// One noise entry, resolved far enough to decide whether the prelude can
/// publish it.
///
/// # Why a magnitude takes a slot at all
///
/// Before W-F13a every magnitude was its own dependence cone, and the cost
/// census said that was the whole cost of taking noise from the CFG:
/// `hicumL2va` at 1.67 times the shipped plan's evaluation and 2.4 times its
/// image, because a magnitude's cone is the deepest part of a compact model's
/// body and the prelude had already computed all of it. A magnitude is an
/// ordinary value of that body, so the fix is the one W-F11 applied to the
/// value entries: publish it once into a slot and let the entry read it.
///
/// # What decides whether it can
///
/// The same thing that decides it for a residual: whether the body computes
/// the value on *every* path. A prelude slot is written where the value is
/// computed, so a slot on a path the evaluation did not take holds the previous
/// evaluation's number rather than the zero an exit read would give.
///
/// An exit read always qualifies — SSA answers `read_variable(psd, exit)` with
/// a value that dominates the exit — so [`NoiseMagnitude::Exit`] entries are
/// published unconditionally. A [`NoiseMagnitude::Site`] entry qualifies
/// exactly when its process is *unguarded*: the lowering writes a process's
/// activation as the constant one at its site and seeds it with zero in the
/// entry block, so [`process_is_unconditional`] reading back that constant is
/// the statement that the site's block dominates the exit — and then the exit
/// read *is* the site value, with nothing merged into it.
///
/// What is left is the guarded site value, which is the one case where the two
/// quantities genuinely differ: the shipped route evaluates the magnitude
/// unconditionally where the body may not reach it, and no slot can hold a
/// number the evaluation did not compute. Those keep the straight-line hoisted
/// copy [`hoisted_site_function`] builds, and [`CfgPlanReport::noise_hoisted`]
/// counts them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoiseMagnitudePlan {
    pub(crate) entry: CfgPlanEntry,
    /// Which quantity the shipped plan holds for this entry.
    source: NoiseMagnitude,
    /// The value the site computed, when the lowering published one.
    site: Option<ValueId>,
    /// The value read at the exit block, and what a prelude publishes when
    /// [`Self::publishable`].
    pub(crate) exit: ValueId,
    /// Whether control flow guards the process this magnitude belongs to.
    guarded: bool,
}

impl NoiseMagnitudePlan {
    /// Whether the exit read is the quantity this entry holds, so the prelude
    /// can publish it. See the type documentation.
    pub(crate) fn publishable(&self) -> bool {
        self.source == NoiseMagnitude::Exit || !self.guarded
    }
}

/// Resolve every noise entry of `model` against `cfg`, or say why it cannot be.
///
/// One decision procedure rather than a step of the builder, because
/// [`crate::native::cfg_prelude_census`] has to reach the same answer: it
/// measures whether the production prelude fits an AArch64 stack frame, and a
/// prelude measured without the magnitudes is not the one production builds.
/// Its traversal of the *value* entries is still its own — see
/// `prelude_inputs` for why the builder must stay a builder — and this is a
/// shared component like [`LiveCurrentTaint`] and [`ShippedColumnLanes`].
///
/// `shipped` is the postfix plan, which is where the quantity each entry holds
/// is recorded; see [`noise_magnitude_source`].
pub(crate) fn noise_magnitude_plans(
    module: &str,
    model: &CompiledModel,
    shipped: &NativeModelPlan,
    cfg: &CfgModel,
) -> Result<Vec<NoiseMagnitudePlan>, CfgPlanRefused> {
    let refuse = |class: CfgPlanRefusal, detail: String| CfgPlanRefused {
        module: module.to_owned(),
        class,
        detail,
    };
    if model.noise_sources.is_empty() {
        return Ok(Vec::new());
    }
    if model.noise_process_schema < 1 {
        return Err(refuse(
            CfgPlanRefusal::NoiseUngrouped,
            format!(
                "{} sources at noise_process_schema={}",
                model.noise_sources.len(),
                model.noise_process_schema
            ),
        ));
    }
    let processes: HashMap<usize, &CfgNoiseProcess> = cfg
        .noise_processes
        .iter()
        .filter_map(|process| {
            usize::try_from(process.process_id)
                .ok()
                .map(|id| (id, process))
        })
        .collect();
    let mut plans: Vec<NoiseMagnitudePlan> = Vec::with_capacity(model.noise_sources.len());
    for (source_index, source) in model.noise_sources.iter().enumerate() {
        let process = processes.get(&source.process_id).ok_or_else(|| {
            refuse(
                CfgPlanRefusal::NoiseUnpaired,
                format!(
                    "shipped source {source_index} names process {}",
                    source.process_id
                ),
            )
        })?;
        let guarded = !process_is_unconditional(&cfg.function, process.active);
        let psd = CfgPlanEntry::NoisePsd(source_index);
        plans.push(NoiseMagnitudePlan {
            entry: psd,
            source: noise_magnitude_source(shipped, psd),
            site: process.site.map(|site| site.psd),
            exit: process.psd,
            guarded,
        });
        match (process.exponent, source.exponent_program.as_ref()) {
            (Some(exit), Some(_)) => {
                let entry = CfgPlanEntry::NoiseExponent(source_index);
                plans.push(NoiseMagnitudePlan {
                    entry,
                    source: noise_magnitude_source(shipped, entry),
                    site: process.site.and_then(|site| site.exponent),
                    exit,
                    guarded,
                });
            }
            (None, None) => {}
            (canonical, shipped) => {
                return Err(refuse(
                    CfgPlanRefusal::NoiseUnpaired,
                    format!(
                        "source {source_index} exponent: canonical={} shipped={}",
                        canonical.is_some(),
                        shipped.is_some()
                    ),
                ));
            }
        }
    }
    Ok(plans)
}

fn noise_magnitude_source(plan: &NativeModelPlan, entry: CfgPlanEntry) -> NoiseMagnitude {
    let program = match entry {
        CfgPlanEntry::NoisePsd(source) => plan.noise_psd.get(source),
        CfgPlanEntry::NoiseExponent(source) => {
            plan.noise_exponents.get(source).and_then(Option::as_ref)
        }
        _ => None,
    };
    // Anything but a postfix program is a shape this route did not build, so
    // the exit read — what it has always lowered — is the conservative answer.
    let Some(PlanProgram::Postfix(program)) = program else {
        return NoiseMagnitude::Exit;
    };
    if program.ops().iter().any(|op| {
        matches!(
            op,
            NativeOp::LoadVariable(_)
                | NativeOp::LoadVariableDyn { .. }
                | NativeOp::LoadDiscreteVariableDyn { .. }
                | NativeOp::LoadPackedVariableDyn { .. }
        )
    }) {
        NoiseMagnitude::Exit
    } else {
        NoiseMagnitude::Site
    }
}

/// Whether the body reaches this process on every path.
///
/// The lowering writes a process's activation as the constant one at its site
/// and seeds it with zero in the entry block, so a source no control flow
/// guards has the constant one and nothing else does.
fn process_is_unconditional(function: &CfgFunction, active: ValueId) -> bool {
    matches!(
        function.value(active).kind,
        CfgValueKind::RealConstant(value) if value == 1.0
    )
}

/// A straight-line copy of `function` carrying every value `roots` reads.
///
/// A site value is defined in the block the source was written in, which a
/// guard may keep off the path to the exit. [`lower_cfg_function_with_columns`] returns the
/// value its exit block holds, so it cannot be asked for one defined under a
/// branch. This builds the function that *can* be asked: one block, the cones
/// of `roots` in an order that defines each value before it is read, and a
/// `Return`.
///
/// Copying the whole value table keeps every id valid, so a caller holds on to
/// the roots it already had; the values no root reads are simply pinned to no
/// block and never emitted.
///
/// # What it will not hoist, and why that is not a refusal
///
/// A cone containing a block parameter — a merge of two paths — is exactly the
/// control flow this is trying to leave behind, and a single block cannot carry
/// it. Such a root is left out and its entry falls back to the exit read, which
/// is what this route lowered before the site values existed: a magnitude the
/// two routes may disagree about, never a wrong one. Refusing the module
/// instead would take its residual and Jacobian entries down over a noise entry
/// nothing has yet shown to be wrong.
struct HoistedSites {
    function: CfgFunction,
    pinned: HashSet<ValueId>,
}

impl HoistedSites {
    /// Whether the single block defines `value`, or `value` is a leaf it may
    /// read. Either way the function can be asked for it.
    fn pins(&self, value: ValueId) -> bool {
        self.pinned.contains(&value)
    }
}

fn hoisted_site_function(function: &CfgFunction, roots: &[ValueId]) -> Option<HoistedSites> {
    if roots.is_empty() {
        return None;
    }
    // Which values the original function defines by an instruction. Everything
    // else a cone reaches is a leaf, which the block model materializes in the
    // entry block itself.
    let mut instruction: HashSet<ValueId> = HashSet::new();
    for block in &function.blocks {
        for value in &block.instructions {
            instruction.insert(value.result);
        }
    }

    let mut order: Vec<ValueId> = Vec::new();
    let mut placed: HashSet<ValueId> = HashSet::new();
    let mut pinned: HashSet<ValueId> = HashSet::new();
    for root in roots {
        // Post-order, iteratively: a compact model's cone is deep enough that
        // recursion here is a stack-overflow waiting for one more model.
        let mut stack = vec![(*root, false)];
        let mut cone = Vec::new();
        let mut hoistable = true;
        let mut seen: HashSet<ValueId> = HashSet::new();
        while let Some((value, expanded)) = stack.pop() {
            if expanded {
                if instruction.contains(&value) && !placed.contains(&value) {
                    cone.push(value);
                }
                continue;
            }
            if !seen.insert(value) {
                continue;
            }
            if matches!(function.value(value).kind, CfgValueKind::BlockParameter) {
                hoistable = false;
                break;
            }
            stack.push((value, true));
            for operand in function.value(value).kind.operands() {
                stack.push((operand, false));
            }
        }
        if !hoistable {
            continue;
        }
        for value in cone {
            if placed.insert(value) {
                order.push(value);
            }
        }
        pinned.insert(*root);
    }
    if pinned.is_empty() {
        return None;
    }
    pinned.extend(order.iter().copied());

    let block = CfgBlock {
        id: crate::canonical_ir::BlockId::from(0usize),
        params: Vec::new(),
        instructions: order
            .into_iter()
            .map(|result| CfgInstruction { result })
            .collect(),
        terminator: CfgTerminator::Return,
    };
    Some(HoistedSites {
        function: CfgFunction {
            entry: crate::canonical_ir::BlockId::from(0usize),
            blocks: vec![block],
            values: function.values.clone(),
            shapes: function.shapes.clone(),
        },
        pinned,
    })
}

/// The block program a structurally absent entry gets: one instruction, one
/// block, returning zero.
fn constant_zero_program() -> JitResult<Program> {
    let entry = BlockId::new(0)?;
    let mut builder = ProgramBuilder::new(&[Vec::new()])?;
    builder.begin_block(entry)?;
    let zero = builder.push(NativeOp::Const(0.0), &[], ValueType::F64)?;
    builder.end_block(BuilderTerminator::Return(zero))?;
    builder.finish(entry, entry)
}

/// Build the CFG route's plan for `model`, or say why it cannot be built.
///
/// Shared setup validates the artifact and builds assignment passes, parameter
/// defaults, static conditions and published current pairs. Residual and
/// Jacobian programs are deferred to CFG lowering, avoiding discarded postfix
/// derivatives and their restrictions on derivative order. Noise programs are
/// replaced below; the complete plan is validated before it can execute.
///
/// # There is no noise scope
///
/// This constructor used to take one, because the noise magnitudes were the one
/// field of the plan the two routes were known to disagree about and W-F12
/// shipped with production asking for the postfix ones. Both reasons are gone —
/// the disagreement was
/// [`a_noise_magnitude_over_a_contribution_current_reads_the_shipped_routes_storage`]
/// and the cost was the per-magnitude cone — so a two-armed selector would have
/// one arm nothing but a census constructs, which is what
/// [`build_default_model_plan`] deleted `PlanRoute` for.
pub(crate) fn build_model_plan_from_canonical_cfg(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> Result<CfgModelPlan, CfgPlanRefused> {
    let module = model.name.to_string();
    let refuse = |class: CfgPlanRefusal, detail: String| CfgPlanRefused {
        module: module.clone(),
        class,
        detail,
    };
    if model
        .stamp_programs
        .iter()
        .any(|stamp| stamp.limiter_correction.is_some())
    {
        return Err(refuse(
            CfgPlanRefusal::Lowering,
            "limiter correction requires the postfix executable plan".into(),
        ));
    }

    // Rooted on what *this* plan reads. The value entries below become
    // prelude-slot loads, so the assignments the shipped entries used to keep
    // alive are never lowered; a refusal further down does not keep this plan,
    // because the fallback rebuilds the postfix one from scratch.
    let mut plan = build_model_plan_with_canonical_ir_for_cfg(model, artifact)
        .map_err(|error| refuse(CfgPlanRefusal::ShippedPlan, error.to_string()))?;

    // The executable lowering, not the generated one: this plan is executed by
    // `VerilogADevice`, which builds instances from whatever terminal list the
    // netlist supplied.
    let source_evaluation = super::plan_builder::requires_source_evaluation(model);
    let mut cfg = if source_evaluation {
        let slots = crate::analog_occurrences::counter_slots(model, artifact)
            .map_err(|error| refuse(CfgPlanRefusal::ShippedPlan, error.to_string()))?;
        let runtime_slots: HashMap<_, _> = model
            .variable_names
            .iter()
            .enumerate()
            .filter(|(slot, _)| slots.binary_search(slot).is_ok())
            .map(|(slot, name)| (name.as_str(), slot))
            .collect();
        let counters = artifact
            .hir
            .variables
            .iter()
            .filter_map(|variable| {
                runtime_slots
                    .get(variable.name.as_str())
                    .map(|&slot| (variable.id, slot))
            })
            .collect();
        CfgModel::from_hir_for_executable_evaluation(&artifact.hir, &artifact.mir, counters)
    } else {
        CfgModel::from_hir_for_executable_backend(&artifact.hir, &artifact.mir)
    }
    .map_err(|diagnostics| {
        refuse(
            CfgPlanRefusal::CfgLowering,
            diagnostics
                .first()
                .map_or_else(|| "unknown".to_string(), |first| first.message.to_string()),
        )
    })?;
    if model.stamp_programs.len() != cfg.residuals.len() {
        return Err(refuse(
            CfgPlanRefusal::EquationsUnpaired,
            format!(
                "{} shipped equations against {} canonical residuals",
                model.stamp_programs.len(),
                cfg.residuals.len()
            ),
        ));
    }

    // A routed model's contributions integrate their own charges: the rewrite
    // its bytecode took (see `crate::row_charge`), here on the CFG this route
    // lowers, before the charges are read off the residuals.
    let mut lanes = Vec::new();
    if let Some(plan) = model.row_charges.as_ref() {
        let recovered = integrate_row_charges(
            &mut cfg.function,
            &mut cfg.residuals,
            plan.held(),
            plan.observed(),
            |lane| plan.lane_operator(lane),
        );
        let programs: Option<Vec<usize>> = recovered.map(|recovered| {
            recovered
                .iter()
                .enumerate()
                .filter_map(|(program, charge)| charge.map(|_| program))
                .collect()
        });
        if programs.as_deref() != Some(plan.programs()) {
            return Err(refuse(
                CfgPlanRefusal::RowChargesUnpaired,
                format!(
                    "the bytecode integrates the charges of stamp programs {:?}, this CFG {programs:?}",
                    plan.programs()
                ),
            ));
        }
        lanes = (0..plan.lane_count())
            .map(|lane| CanonicalStateSite {
                operator: plan.lane_operator(lane),
                kind: CanonicalStateOperator::Ddt,
                slot: u32::try_from(plan.lane_slot(lane)).unwrap_or(u32::MAX),
            })
            .collect();
    }

    // Charges first: the extraction *builds* the values a scaled or summed
    // charge needs (`k * ddt(q)` stores `k * q`, which exists nowhere until it
    // is spliced in), so it has to run before the state allocation is read off
    // the function and before anything is differentiated.
    let charges = stored_charges(&mut cfg.function, &cfg.residuals);
    let state = CfgStateAllocation::build_with_lanes(&artifact.hir, &cfg.function, &lanes)
        .map_err(|errors| {
            refuse(
                CfgPlanRefusal::StateAllocation,
                errors
                    .first()
                    .map_or_else(|| "unknown".to_string(), ToString::to_string),
            )
        })?;

    let (seeds, correction_lane) = derivative_seeds(&cfg, &artifact.mir);
    let probe = crate::ir::cut_probe_slot(&model.variable_names);
    let low = crate::ir::cut_scale_slot(&model.variable_names);
    let probe_input = probe
        .map(|_| {
            u32::try_from(model.event_state_variables.len()).map_err(|_| {
                refuse(
                    CfgPlanRefusal::Differentiate,
                    "too many variable inputs for a probe binding".into(),
                )
            })
        })
        .transpose()?;
    let mut differentiated = differentiate_with_probe(
        &cfg.function,
        &seeds,
        probe_input.map(|slot| (slot, low.is_some())),
    )
    .map_err(|error| refuse(CfgPlanRefusal::Differentiate, format!("{error:?}")))?;
    // Every read-out before anything lowers: taking one appends an instruction,
    // so a function captured earlier would not contain the later ones.
    let jacobian_rows: Vec<Vec<Option<ValueId>>> = cfg
        .residuals
        .iter()
        .map(|residual| differentiated.derivative_row(*residual))
        .collect();
    let reactive_rows: Vec<Vec<Option<ValueId>>> = charges
        .iter()
        .map(|charge| match charge {
            Some(charge) => differentiated.derivative_row(*charge),
            None => Vec::new(),
        })
        .collect();
    let scalarized = scalarize_lanes(&differentiated.function)
        .map_err(|error| refuse(CfgPlanRefusal::Scalarize, error.to_string()))?;

    let branch_unknowns = canonical_branch_unknown_runtime_map(model, &artifact.mir)
        .map_err(|error| refuse(CfgPlanRefusal::ShippedPlan, error.to_string()))?;
    // The CFG numbers event-controlled state in HIR declaration order; the
    // runtime numbers every variable the model has. Names are what the two
    // spaces share.
    let mut event_state_variables: Vec<Option<usize>> = artifact
        .hir
        .variables
        .iter()
        .filter(|variable| variable.is_state)
        .map(|variable| {
            model
                .variable_names
                .iter()
                .position(|name| *name == variable.name)
        })
        .collect();
    // EvaluationInput reads and candidate publications address the compact
    // state layout directly. Require declaration order to match the runtime.
    if (source_evaluation
        || artifact
            .hir
            .variables
            .iter()
            .any(|variable| variable.retains_input)
        || !model.switch_branch_variables.is_empty())
        && (event_state_variables.len() != model.event_state_variables.len()
            || event_state_variables
                .iter()
                .zip(&model.event_state_variables)
                .any(|(actual, expected)| *actual != Some(*expected)))
    {
        return Err(refuse(
            CfgPlanRefusal::ShippedPlan,
            "canonical candidate slots disagree with the runtime state layout".into(),
        ));
    }
    // Read-only probe bindings follow all real event inputs. They do
    // not participate in event history or checkpoints.
    if let Some(index) = probe_input {
        if index as usize != event_state_variables.len() {
            return Err(refuse(
                CfgPlanRefusal::ShippedPlan,
                "the probe input would alias an event variable".into(),
            ));
        }
        event_state_variables.push(probe);
        if low.is_some() {
            event_state_variables.push(low);
        }
    }
    let mut bindings = CfgRuntimeBindings::from_mir(
        module.as_str(),
        &artifact.mir,
        branch_unknowns,
        event_state_variables,
    );
    bindings.dynamic_ddx = model.has_dynamic_ddx;
    let slots = StateSlotMapping::build(model, &artifact.hir, &artifact.mir);

    let mut report = CfgPlanReport::default();

    // One lowering closure, so every entry reaches the block model by the same
    // three steps: prune to the output, lower, adopt through the module's slot
    // mapping.
    let lower = |function: &CfgFunction,
                 columns: &PeriodicColumns,
                 output: ValueId,
                 entry: CfgPlanEntry,
                 report: &mut CfgPlanReport|
     -> Result<PlanProgram, CfgPlanRefused> {
        let (pruned, outputs, columns) = columns.prune(function, &[output]);
        let program =
            lower_cfg_function_with_columns(&pruned, outputs[0], &state, &bindings, &columns)
                .map_err(|error| refuse(CfgPlanRefusal::Lowering, format!("{entry}: {error}")))?;
        let instructions = program.instructions().len();
        if report
            .largest_entry
            .is_none_or(|(_, largest)| instructions > largest)
        {
            report.largest_entry = Some((entry, instructions));
        }
        let adopted = BlockProgram::adopt(module.as_str(), program, &slots)
            .map_err(|error| refuse(CfgPlanRefusal::SlotUnclaimed, format!("{entry}: {error}")))?;
        Ok(PlanProgram::Blocks(adopted))
    };

    let scalar = |value: ValueId, entry: CfgPlanEntry| -> Result<ValueId, CfgPlanRefused> {
        scalarized
            .scalar(value)
            .ok_or_else(|| refuse(CfgPlanRefusal::NoScalar, entry.to_string()))
    };

    // The lane a shipped column stands for, refusing the module if the two
    // routes have numbered the unknowns differently. The limiter correction is
    // a displacement rather than a coordinate, so a shipped column landing on
    // it would mean the same thing.
    let column_lanes = ShippedColumnLanes::build(model, &artifact.mir)
        .map_err(|error| refuse(CfgPlanRefusal::LaneUnmapped, error.to_string()))?;
    let require_lane = |axis: &ColumnAxis, entry: CfgPlanEntry| -> Result<usize, CfgPlanRefused> {
        let Some(lane) = column_lanes.lane(axis) else {
            return Err(refuse(
                CfgPlanRefusal::LaneUnmapped,
                format!("{entry}: {axis:?} leads no branch unknown"),
            ));
        };
        if lane >= seeds.len() || Some(lane) == correction_lane {
            return Err(refuse(
                CfgPlanRefusal::LaneUnmapped,
                format!("{entry}: lane {lane} of {} seeds", seeds.len()),
            ));
        }
        Ok(lane)
    };
    let columns = periodic_columns(
        model,
        &artifact.mir,
        &scalarized,
        &column_lanes,
        correction_lane,
    );
    let no_columns = PeriodicColumns::default();

    // ---- stamp values and Jacobians ------------------------------------
    //
    // Both come off the *scalarized differentiated* body rather than the
    // primal, and that is not incidental: a primal CFG containing an
    // undifferentiated `ddx` has no value until the pass that resolves one has
    // run, and ten shipped modules are in that position. Running the pass first
    // is what makes their residuals lowerable at all.
    //
    // Every entry of every stamp is gathered first and lowered *once*, through
    // one [`CfgPrelude`]. Slicing a cone per entry is what made the CFG route's
    // image explode — Σ cone / union ran from 24 on asmesd to 383 on asmhemt,
    // and the fused stamp kernel inlined every one of them a second time — and
    // the cones overlapped because they are all values of one function. The
    // prelude computes each of them once into a slot and each entry becomes the
    // single instruction that reads it.
    let mut entries: Vec<(CfgPlanEntry, ValueId)> = Vec::new();
    for (stamp_index, stamp) in model.stamp_programs.iter().enumerate() {
        let stamp_entry = CfgPlanEntry::StampValue(stamp_index);
        entries.push((
            stamp_entry,
            scalar(cfg.residuals[stamp_index], stamp_entry)?,
        ));
        for (entry_index, jacobian) in stamp.jacobian_programs.iter().enumerate() {
            let entry = CfgPlanEntry::Jacobian(stamp_index, entry_index);
            let lane = require_lane(&jacobian.col_axis, entry)?;
            if let Some(value) = jacobian_rows[stamp_index].get(lane).copied().flatten() {
                entries.push((entry, scalar(value, entry)?));
            }
        }
        for (entry_index, reactive) in stamp.reactive_jacobians.iter().enumerate() {
            let entry = CfgPlanEntry::ReactiveJacobian(stamp_index, entry_index);
            let lane = require_lane(&reactive.col_axis, entry)?;
            if let Some(value) = reactive_rows[stamp_index].get(lane).copied().flatten() {
                entries.push((entry, scalar(value, entry)?));
            }
        }
    }
    let entry_values: HashMap<CfgPlanEntry, ValueId> = entries.iter().copied().collect();

    // ---- the noise magnitudes, resolved before the prelude --------------
    //
    // A magnitude is an ordinary value of the body, so it belongs in the same
    // prelude every other entry reads from, and this is resolved here because
    // the prelude is built below and its outputs have to be known first.
    //
    // Which quantity each entry holds is [`noise_magnitude_source`]'s decision
    // and is unchanged; what is decided here is where the entry gets it. See
    // [`NoiseMagnitudePlan`].
    let noise_magnitudes = noise_magnitude_plans(module.as_str(), model, &plan, &cfg)?;

    // A value that reads a contribution current is ordered against the
    // residuals before it, and the prelude runs before all of them. Those
    // entries keep the cone they have always had; see [`LiveCurrentTaint`].
    let taint = LiveCurrentTaint::build(&scalarized.function);
    let (published, deferred): (Vec<_>, Vec<_>) = entries
        .iter()
        .copied()
        .partition(|(_, value)| taint.publishable(*value));
    report.live_current_entries = deferred.len();
    report.live_current_control_flow = taint.taints_control_flow();

    // The magnitudes that join them, on the same two conditions every other
    // entry meets: the scalarizer has a scalar for the value, and the value
    // does not read a contribution current the evaluation publishes after the
    // prelude runs.
    let noise_published: Vec<(CfgPlanEntry, ValueId)> = noise_magnitudes
        .iter()
        .filter(|magnitude| magnitude.publishable())
        .filter_map(|magnitude| {
            scalarized
                .scalar(magnitude.exit)
                .filter(|value| taint.publishable(*value))
                .map(|value| (magnitude.entry, value))
        })
        .collect();
    let prelude_entries: Vec<(CfgPlanEntry, ValueId)> = published
        .iter()
        .copied()
        .chain(noise_published.iter().copied())
        .collect();

    // Event-bearing bodies publish every named value in the numerical pass;
    // other bodies publish ordinary retained writes and branch kinds here.
    // Required candidates cannot fall back to uninitialized storage.
    let mut candidate_publications = Vec::new();
    let mut read_back_publications = Vec::new();
    if source_evaluation {
        for (variable, output) in artifact.hir.variables.iter().zip(&cfg.observation_roots) {
            if !variable.is_state
                && !super::plan_builder::native_assignment_root_is_externally_observable(
                    &variable.name,
                )
            {
                continue;
            }
            let slot = model
                .variable_names
                .iter()
                .position(|name| *name == variable.name)
                .ok_or_else(|| {
                    refuse(
                        CfgPlanRefusal::ShippedPlan,
                        "source publication has no runtime variable".into(),
                    )
                })?;
            let value = scalarized.scalar(*output).ok_or_else(|| {
                refuse(
                    CfgPlanRefusal::NoScalar,
                    "source publication has no scalar output".into(),
                )
            })?;
            if !taint.publishable(value) {
                return Err(refuse(
                    CfgPlanRefusal::PreludeLiveCurrent,
                    "source publication requires a later contribution current".into(),
                ));
            }
            // A name something reads back during the run: the next evaluation
            // (state, a retained input, a switch branch's kind) or a
            // discrete-domain reader. Every other name is published for the
            // operating-point report and nothing else.
            if variable.is_state
                || variable.retains_input
                || crate::semantic::is_integral_rebase_input(&variable.name)
                || model
                    .evaluation_input_variables
                    .binary_search(&slot)
                    .is_ok()
                || model.switch_branch_variables.binary_search(&slot).is_ok()
                || model.event_state_variables.binary_search(&slot).is_ok()
                || artifact
                    .mir
                    .digital_observations
                    .binary_search_by(|name| name.as_str().cmp(variable.name.as_str()))
                    .is_ok()
            {
                read_back_publications.push(value);
            }
            candidate_publications.push((value, slot));
        }
    } else {
        for &variable in model
            .evaluation_input_variables
            .iter()
            .chain(&model.switch_branch_variables)
        {
            let state_slot = model
                .event_state_variables
                .binary_search(&variable)
                .map_err(|_| {
                    refuse(
                        CfgPlanRefusal::ShippedPlan,
                        "canonical candidate has no state slot".into(),
                    )
                })?;
            let value = cfg
                .event_state_candidates
                .get(state_slot)
                .and_then(|value| scalarized.scalar(*value))
                .ok_or_else(|| {
                    refuse(
                        CfgPlanRefusal::NoScalar,
                        "canonical candidate has no scalar output".into(),
                    )
                })?;
            if !taint.publishable(value) {
                return Err(refuse(
                CfgPlanRefusal::PreludeLiveCurrent,
                "canonical candidate depends on a contribution current published after the prelude"
                    .into(),
            ));
            }
            candidate_publications.push((value, variable));
        }
    }

    let mut task_effects: Vec<_> = if source_evaluation {
        scalarized
            .function
            .values
            .iter()
            .filter(|value| {
                matches!(
                    value.kind,
                    CfgValueKind::AnalogTask(_) | CfgValueKind::AnalogCounter { .. }
                )
            })
            .map(|value| value.id)
            .collect()
    } else {
        Vec::new()
    };
    // A readback requested after several accepted steps still needs the
    // original site's history. The routed residual no longer keeps it live.
    if let Some(plan) = &model.row_charges
        && !plan.observed().is_empty()
    {
        task_effects.extend(scalarized.function.values.iter().filter_map(|value| {
            matches!(value.kind, CfgValueKind::Ddt { operator, .. } if plan.observed().contains(&operator))
                .then_some(value.id)
        }));
    }
    // The source-evaluation prelude publishes every name the module declares,
    // so it computes the operating-point outputs in every trial. A `ddx` among
    // them must not fail that trial: nothing the trial solves reads it. Only
    // the prelude's copy is relaxed; every cone lowered below keeps its checks.
    let relaxed_prelude = source_evaluation.then(|| {
        let solved: Vec<ValueId> = prelude_entries
            .iter()
            .map(|(_, value)| *value)
            .chain(read_back_publications.iter().copied())
            .chain(task_effects.iter().copied())
            .collect();
        release_report_only_derivative_checks(&scalarized.function, &solved)
    });
    report.report_only_derivatives = relaxed_prelude
        .as_ref()
        .map_or(0, |(_, released)| *released);
    let prelude_function = relaxed_prelude
        .as_ref()
        .map_or(&scalarized.function, |(function, _)| function);
    let prelude = if prelude_entries.is_empty()
        && candidate_publications.is_empty()
        && task_effects.is_empty()
    {
        None
    } else {
        let built = if candidate_publications.is_empty() && task_effects.is_empty() {
            CfgPrelude::build_with_variables(
                module.as_str(),
                prelude_function,
                &prelude_entries,
                &state,
                &bindings,
                &slots,
                VariablePublications::default(),
                &columns,
            )
        } else {
            CfgPrelude::build_with_variables(
                module.as_str(),
                prelude_function,
                &prelude_entries,
                &state,
                &bindings,
                &slots,
                VariablePublications {
                    values: &candidate_publications,
                    count: model.num_variables,
                    effects: &task_effects,
                },
                &columns,
            )
        };
        match built {
            Ok(prelude) => Some(prelude),
            // A prelude that will not build costs size and nothing else: every
            // entry goes back to the cone this route lowered before there was
            // one. Refusing the module instead would take a plan that builds
            // down over an optimization, and the union is *harder* to lower
            // than any single cone — it keeps every surviving block's control
            // flow, so a `ddt` under a condition that no one entry's cone
            // reaches is in the union's (mvsg_cmc, measured). The class is
            // recorded rather than swallowed; the size census prints it.
            Err(refused) => {
                if !candidate_publications.is_empty() || !task_effects.is_empty() {
                    // Candidate publications and ordered calls are required.
                    // A plan that lost them must never execute.
                    return Err(refused);
                }
                report.prelude_refused = Some(refused.class);
                None
            }
        }
    };
    report.prelude_slots = prelude.as_ref().map_or(0, CfgPrelude::slot_count);
    report.prelude_instructions = prelude
        .as_ref()
        .map_or(0, |prelude| prelude.program().ssa().instructions().len());

    // The cones the prelude does not cover, sliced once as a group and then per
    // entry inside that slice — the same two-level prune the whole loop used
    // before, kept because it is what bounds the cost of a module that does
    // have probes.
    let deferred: Vec<(CfgPlanEntry, ValueId)> = if prelude.is_some() {
        deferred
    } else {
        entries.clone()
    };
    let deferred_outputs: Vec<ValueId> = deferred.iter().map(|(_, value)| *value).collect();
    let (deferred_function, deferred_mapped, deferred_columns) =
        columns.prune(&scalarized.function, &deferred_outputs);
    let deferred_values: HashMap<CfgPlanEntry, ValueId> = deferred
        .iter()
        .map(|(entry, _)| *entry)
        .zip(deferred_mapped)
        .collect();

    // One entry's program: a slot read where the prelude publishes it, its own
    // cone where it does not.
    let entry_program = |entry: CfgPlanEntry,
                         report: &mut CfgPlanReport|
     -> Result<PlanProgram, CfgPlanRefused> {
        if let Some(program) = prelude.as_ref().and_then(|p| p.entry_program(entry)) {
            let program = program
                .map_err(|error| refuse(CfgPlanRefusal::Lowering, format!("{entry}: {error}")))?;
            let adopted =
                BlockProgram::adopt(module.as_str(), program, &slots).map_err(|error| {
                    refuse(CfgPlanRefusal::SlotUnclaimed, format!("{entry}: {error}"))
                })?;
            return Ok(PlanProgram::Blocks(adopted));
        }
        let output = deferred_values.get(&entry).copied().ok_or_else(|| {
            refuse(
                CfgPlanRefusal::Lowering,
                format!("{entry} has neither a prelude slot nor a cone"),
            )
        })?;
        lower(&deferred_function, &deferred_columns, output, entry, report)
    };

    let mut stamp_values = Vec::with_capacity(model.stamp_programs.len());
    let mut jacobians = Vec::with_capacity(model.stamp_programs.len());
    let mut reactive_jacobians = Vec::with_capacity(model.stamp_programs.len());
    for (stamp_index, stamp) in model.stamp_programs.iter().enumerate() {
        let stamp_entry = CfgPlanEntry::StampValue(stamp_index);
        stamp_values.push(entry_program(stamp_entry, &mut report)?);
        report.stamp_values += 1;

        let mut row = Vec::with_capacity(stamp.jacobian_programs.len());
        for entry_index in 0..stamp.jacobian_programs.len() {
            let entry = CfgPlanEntry::Jacobian(stamp_index, entry_index);
            match entry_values.get(&entry).copied() {
                Some(_) => {
                    row.push(entry_program(entry, &mut report)?);
                    report.jacobians += 1;
                }
                None => {
                    report.structural_zeros.push(entry);
                    row.push(PlanProgram::Blocks(
                        BlockProgram::adopt(
                            module.as_str(),
                            constant_zero_program().map_err(|error| {
                                refuse(CfgPlanRefusal::Lowering, format!("{entry}: {error}"))
                            })?,
                            &slots,
                        )
                        .map_err(|error| {
                            refuse(CfgPlanRefusal::SlotUnclaimed, format!("{entry}: {error}"))
                        })?,
                    ));
                }
            }
        }
        jacobians.push(row);

        let mut reactive_row = Vec::with_capacity(stamp.reactive_jacobians.len());
        if !stamp.reactive_jacobians.is_empty() && charges[stamp_index].is_none() {
            return Err(refuse(
                CfgPlanRefusal::ChargeMissing,
                format!(
                    "stamp {stamp_index} has {} shipped reactive entries and no stored charge",
                    stamp.reactive_jacobians.len()
                ),
            ));
        }
        for entry_index in 0..stamp.reactive_jacobians.len() {
            let entry = CfgPlanEntry::ReactiveJacobian(stamp_index, entry_index);
            match entry_values.get(&entry).copied() {
                Some(_) => {
                    reactive_row.push(entry_program(entry, &mut report)?);
                    report.reactive_jacobians += 1;
                }
                None => {
                    report.structural_zeros.push(entry);
                    reactive_row.push(PlanProgram::Blocks(
                        BlockProgram::adopt(
                            module.as_str(),
                            constant_zero_program().map_err(|error| {
                                refuse(CfgPlanRefusal::Lowering, format!("{entry}: {error}"))
                            })?,
                            &slots,
                        )
                        .map_err(|error| {
                            refuse(CfgPlanRefusal::SlotUnclaimed, format!("{entry}: {error}"))
                        })?,
                    ));
                }
            }
        }
        reactive_jacobians.push(reactive_row);
    }

    // ---- noise ---------------------------------------------------------
    //
    // A noise magnitude is an ordinary value of the body, so the prelude
    // publishes it like any other: every entry
    // [`NoiseMagnitudePlan::publishable`] admits is one `LoadPreludeSlot`
    // reading what the prelude has already computed. That is the whole of the
    // cost fix — before it each magnitude was a fresh cone over the deepest
    // part of a compact model, which is why taking noise from the CFG cost 1.67
    // times the evaluation and 2.4 times the image on `hicumL2va`.
    //
    // What is left is the guarded site value, which no slot can hold: the
    // shipped route evaluates it unconditionally where the body may not reach
    // it. Those lower from the primal, through one straight-line hoisted copy
    // shared by all of them, and the shipped emitter's two-pass rule is kept
    // because six shipped models read a `ddx` inside a noise power and only the
    // AD pass resolves one.
    let (noise_psd, noise_exponents) = {
        {
            let slot_of = |entry: CfgPlanEntry| prelude.as_ref().and_then(|p| p.slot(entry));

            // The magnitudes the prelude did not take, gathered before anything
            // is lowered: they are hoisted together, into one straight-line
            // copy of the body per function, so a module with eighteen of them
            // pays for one walk rather than eighteen.
            let site_roots: Vec<ValueId> = noise_magnitudes
                .iter()
                .filter(|magnitude| {
                    magnitude.source == NoiseMagnitude::Site && slot_of(magnitude.entry).is_none()
                })
                .filter_map(|magnitude| magnitude.site)
                .collect();
            let primal_sites = hoisted_site_function(&cfg.function, &site_roots);
            let scalarized_sites = hoisted_site_function(
                &scalarized.function,
                &site_roots
                    .iter()
                    .filter_map(|root| scalarized.scalar(*root))
                    .collect::<Vec<_>>(),
            );

            // A prelude slot where the prelude published one, the site value
            // where the shipped route computes the magnitude unconditionally
            // under a guard, and the exit read where neither applies — which is
            // what this route lowered before either existed.
            let magnitude = |magnitude: &NoiseMagnitudePlan,
                             report: &mut CfgPlanReport|
             -> Result<PlanProgram, CfgPlanRefused> {
                let entry = magnitude.entry;
                if let Some(slot) = slot_of(entry) {
                    let program = slot_read_program(slot).map_err(|error| {
                        refuse(CfgPlanRefusal::Lowering, format!("{entry}: {error}"))
                    })?;
                    let adopted =
                        BlockProgram::adopt(module.as_str(), program, &slots).map_err(|error| {
                            refuse(CfgPlanRefusal::SlotUnclaimed, format!("{entry}: {error}"))
                        })?;
                    report.noise_prelude_slots += 1;
                    if magnitude.guarded {
                        report.noise_guarded_reads.push(entry);
                    }
                    return Ok(PlanProgram::Blocks(adopted));
                }
                let hoisted = match (magnitude.site, magnitude.source) {
                    (Some(site), NoiseMagnitude::Site) => primal_sites
                        .as_ref()
                        .filter(|function| function.pins(site))
                        .map(|function| (&function.function, site)),
                    _ => None,
                };
                if let Some((function, value)) = hoisted {
                    report.noise_hoisted += 1;
                    match lower(function, &no_columns, value, entry, report) {
                        Ok(program) => return Ok(program),
                        Err(primal) if primal.class != CfgPlanRefusal::Lowering => {
                            return Err(primal);
                        }
                        // A `ddx` inside the magnitude, resolved only by the
                        // derivative pass: the same two-pass rule the exit
                        // read follows, over the hoisted copy.
                        Err(primal) => {
                            let resolved = magnitude.site.and_then(|site| scalarized.scalar(site));
                            if let Some(resolved) = resolved
                                && let Some(function) = scalarized_sites
                                    .as_ref()
                                    .filter(|function| function.pins(resolved))
                            {
                                let program = lower(
                                    &function.function,
                                    &no_columns,
                                    resolved,
                                    entry,
                                    report,
                                )?;
                                report.noise_from_differentiated += 1;
                                return Ok(program);
                            }
                            return Err(primal);
                        }
                    }
                }
                if magnitude.guarded {
                    report.noise_guarded_reads.push(entry);
                }
                match lower(&cfg.function, &no_columns, magnitude.exit, entry, report) {
                    Ok(program) => Ok(program),
                    Err(primal) if primal.class == CfgPlanRefusal::Lowering => {
                        let Some(resolved) = scalarized.scalar(magnitude.exit) else {
                            return Err(primal);
                        };
                        let program =
                            lower(&scalarized.function, &no_columns, resolved, entry, report)?;
                        report.noise_from_differentiated += 1;
                        Ok(program)
                    }
                    Err(other) => Err(other),
                }
            };

            let mut noise_psd = Vec::with_capacity(model.noise_sources.len());
            let mut noise_exponents: Vec<Option<PlanProgram>> = std::iter::repeat_with(|| None)
                .take(model.noise_sources.len())
                .collect();
            for entry in &noise_magnitudes {
                let program = magnitude(entry, &mut report)?;
                report.noise_values += 1;
                match entry.entry {
                    // One per source, in source order, which is the order
                    // `noise_magnitudes` was gathered in.
                    CfgPlanEntry::NoisePsd(source) => {
                        debug_assert_eq!(noise_psd.len(), source);
                        noise_psd.push(program);
                    }
                    CfgPlanEntry::NoiseExponent(source) => noise_exponents[source] = Some(program),
                    other => {
                        return Err(refuse(
                            CfgPlanRefusal::NoiseUnpaired,
                            format!("{other} is not a noise magnitude"),
                        ));
                    }
                }
            }
            (noise_psd, noise_exponents)
        }
    };

    // ---- the read-sets the runtime validates a dispatch against ---------
    //
    // Recomputed from the block programs rather than carried over: the two
    // routes do not reach the same unknowns, and a borrowed set would describe
    // a program that was never compiled.
    let dependencies = &mut plan.current_dependencies;
    // The prelude's, first: a slot-read entry has no read-set of its own any
    // more, so the reads it used to declare are the prelude's now and the
    // runtime has to be told where they went.
    dependencies.prelude_branch_unknowns = prelude
        .as_ref()
        .map(|prelude| {
            PlanProgramRef::Blocks(prelude.program())
                .branch_unknown_dependencies()
                .to_vec()
        })
        .unwrap_or_default();
    dependencies.stamp_values = read_set(&stamp_values, PlanProgram::current_pair_dependencies);
    dependencies.stamp_value_prior_currents =
        read_set(&stamp_values, PlanProgram::prior_current_dependencies);
    dependencies.stamp_value_branch_unknowns =
        read_set(&stamp_values, PlanProgram::branch_unknown_dependencies);
    dependencies.jacobians = read_set_rows(&jacobians, PlanProgram::current_pair_dependencies);
    dependencies.jacobian_prior_currents =
        read_set_rows(&jacobians, PlanProgram::prior_current_dependencies);
    dependencies.jacobian_branch_unknowns =
        read_set_rows(&jacobians, PlanProgram::branch_unknown_dependencies);
    dependencies.reactive_jacobians =
        read_set_rows(&reactive_jacobians, PlanProgram::current_pair_dependencies);
    dependencies.reactive_jacobian_prior_currents =
        read_set_rows(&reactive_jacobians, PlanProgram::prior_current_dependencies);
    dependencies.reactive_jacobian_branch_unknowns = read_set_rows(
        &reactive_jacobians,
        PlanProgram::branch_unknown_dependencies,
    );
    dependencies.noise_psd = read_set(&noise_psd, PlanProgram::current_pair_dependencies);
    dependencies.noise_psd_prior_currents =
        read_set(&noise_psd, PlanProgram::prior_current_dependencies);
    dependencies.noise_psd_branch_unknowns =
        read_set(&noise_psd, PlanProgram::branch_unknown_dependencies);
    dependencies.noise_exponents =
        read_set_optional(&noise_exponents, PlanProgram::current_pair_dependencies);
    dependencies.noise_exponent_prior_currents =
        read_set_optional(&noise_exponents, PlanProgram::prior_current_dependencies);
    dependencies.noise_exponent_branch_unknowns =
        read_set_optional(&noise_exponents, PlanProgram::branch_unknown_dependencies);

    plan.prelude = prelude.map(|prelude| NativePrelude {
        slot_count: prelude.slot_count(),
        program: PlanProgram::Blocks(prelude.into_program()),
    });
    plan.stamp_values = stamp_values;
    plan.limiter_corrections = (0..model.stamp_programs.len()).map(|_| None).collect();
    plan.jacobians = jacobians;
    plan.reactive_jacobians = reactive_jacobians;
    if model.has_dynamic_ddx {
        // A prelude publishes complete values. Every slot read is a
        // standalone entry, so the products all occur in its writer.
        for program in plan
            .prelude
            .iter_mut()
            .map(|p| &mut p.program)
            .chain(plan.jacobians.iter_mut().flatten())
        {
            if let PlanProgram::Blocks(body) = program {
                body.mark_tangent_products(&model.variable_names);
            }
        }
    }
    plan.noise_psd = noise_psd;
    plan.noise_exponents = noise_exponents;
    plan.validate_shape(model)
        .map_err(|error| refuse(CfgPlanRefusal::EquationsUnpaired, error.to_string()))?;
    plan.one_step_dae_split_safe =
        crate::canonical_ir::charge::validated_one_step_split(model, artifact);
    Ok(CfgModelPlan {
        plan,
        #[cfg(all(test, feature = "native"))]
        report,
    })
}

/// A copy of `function` in which every `ddx` that nothing in `solved` reads
/// returns its derivative unchecked, and how many such `ddx` there were.
///
/// A `ddx` lowers to `CheckedValue(primal, derivative)`, which fails the
/// evaluation when either operand is not finite, so that the Newton trial is
/// retried. That is right for a derivative the trial solves with. It is wrong
/// for one whose only reader is a name published for the operating-point
/// report, such as BSIM-SOI's `GM = ddx(IDS, V(gi))` and its capacitance
/// matrix: nothing the trial solves reads it, and refusing the trial over it
/// refuses an iterate whose equations are finite. ngspice-46 computes those
/// outputs in every load (`src/osdi/osdiload.c:146` sets `CALC_OP`
/// unconditionally), Xyce 7.10 computes them in `updateIntermediateVars`,
/// which every Newton iteration's `updatePrimaryState` calls
/// (`N_DEV_ADMSbsimcmg_111.C:24117` and `:44148`), and neither checks them;
/// OpenVAF lowers `ddx` to the plain derivative (`hir_lower/src/expr.rs:594`).
/// The derivative is what they report, finite or not, and so is it here.
///
/// Besides `solved`, the evaluation reads every branch condition, so a
/// derivative that decides control flow keeps its check, and every
/// instruction that is not pure arithmetic: an analog operator's state, an
/// event detector, an index, a task. A `ddx` none of those reach is read only
/// by the report.
fn release_report_only_derivative_checks(
    function: &CfgFunction,
    solved: &[ValueId],
) -> (CfgFunction, usize) {
    let mut live = vec![false; function.values.len()];
    let mut worklist: Vec<ValueId> = Vec::new();
    let mark = |id: ValueId, live: &mut Vec<bool>, worklist: &mut Vec<ValueId>| {
        if !live[usize::from(id)] {
            live[usize::from(id)] = true;
            worklist.push(id);
        }
    };
    for &value in solved {
        mark(value, &mut live, &mut worklist);
    }
    // Every edge's arguments, by the block they enter, so a merge reached
    // below finds what supplies it without rescanning the function.
    let mut merges: HashMap<ValueId, (usize, usize)> = HashMap::new();
    let mut incoming: Vec<Vec<&[ValueId]>> = vec![Vec::new(); function.blocks.len()];
    for (index, block) in function.blocks.iter().enumerate() {
        for (position, param) in block.params.iter().enumerate() {
            merges.insert(*param, (index, position));
        }
        for instruction in &block.instructions {
            let pure = match &function.value(instruction.result).kind {
                CfgValueKind::Binary { op, .. } => *op != CfgBinaryOp::DiscreteValue,
                CfgValueKind::Unary { .. }
                | CfgValueKind::Select { .. }
                | CfgValueKind::SumProductsDiv { .. } => true,
                _ => false,
            };
            if !pure {
                mark(instruction.result, &mut live, &mut worklist);
            }
        }
        match &block.terminator {
            CfgTerminator::Jump { target, args } => incoming[usize::from(*target)].push(args),
            CfgTerminator::Branch {
                condition,
                then_target,
                then_args,
                else_target,
                else_args,
            } => {
                mark(*condition, &mut live, &mut worklist);
                incoming[usize::from(*then_target)].push(then_args);
                incoming[usize::from(*else_target)].push(else_args);
            }
            CfgTerminator::Wait {
                wait,
                resume,
                resume_args,
            } => {
                for operand in wait.operands() {
                    mark(operand, &mut live, &mut worklist);
                }
                incoming[usize::from(*resume)].push(resume_args);
            }
            CfgTerminator::Return | CfgTerminator::Unset => {}
        }
    }
    // A merge is read when something reads it, and then so is the argument
    // every edge into it supplies.
    while let Some(id) = worklist.pop() {
        for operand in function.value(id).kind.operands() {
            mark(operand, &mut live, &mut worklist);
        }
        if let Some(&(block, position)) = merges.get(&id) {
            for args in &incoming[block] {
                if let Some(&argument) = args.get(position) {
                    mark(argument, &mut live, &mut worklist);
                }
            }
        }
    }

    let mut relaxed = function.clone();
    let mut one = None;
    let mut released = 0;
    for (index, value) in function.values.iter().enumerate() {
        let CfgValueKind::Binary {
            op: CfgBinaryOp::CheckedValue,
            right: derivative,
            ..
        } = value.kind
        else {
            continue;
        };
        if live[index] {
            continue;
        }
        // `1 * d` is `d` exactly, NaN and infinities included: the identity
        // the derivative pass already writes for a single-term `ddx`.
        let one = *one.get_or_insert_with(|| {
            let id = ValueId::from(relaxed.values.len());
            relaxed.values.push(CfgValue {
                id,
                value_type: CfgValueType::Real,
                kind: CfgValueKind::RealConstant(1.0),
            });
            id
        });
        relaxed.values[index].kind = CfgValueKind::Binary {
            op: CfgBinaryOp::Mul,
            left: one,
            right: derivative,
        };
        released += 1;
    }
    (relaxed, released)
}

/// The plan every backend compiles.
///
/// x64, AArch64 and the WASM JIT all enter here, and what they get is the CFG
/// route's plan, with the postfix plan as the fallback for a module the CFG
/// route refuses. A refusal reaches the `[JIT]` log seam a failed native compile
/// already uses, so a module that quietly stopped taking the CFG route is
/// visible in the same place a module that quietly stopped compiling is.
///
/// # Why this is the CFG route, and this is the evidence
///
/// W-F3c built the CFG route into this constructor and measured it against the
/// estate. Six tests turned red, and not one was rounding: each was a construct
/// the CFG lowering treated differently from MIR, where the CFG plan *builds*
/// and computes another number. `$port_connected` (6.0 against 0.0 on an
/// omitted terminal), `$simparam` (0.0 against a gmin of 1e-12), a
/// contribution-current probe (a Jacobian entry of 4.5 against 2.5), an array
/// variable's declaration initializer, an event-controlled variable across a
/// rejected step (2.0 against 1.0), and `hypot`/`atan2` under a `ddx`, where the
/// scalar derivative rules fall through to a zero.
///
/// These divergences are covered by [`a_closed_divergence_takes_the_cfg_route`]
/// and the mathematical derivative tests. Scalar and packed AD both implement
/// `hypot` and `atan2`, including nested derivatives. Their binary-operator
/// matches are exhaustive so a new operation cannot silently get zero tangents.
///
/// * `$port_connected` folded to `1.0`. It is now a runtime leaf on every
///   backend, the generated one included, and a card that omits a trailing
///   terminal reads 0 for it on either route. `$simparam` reads the shared
///   simulator environment; explicit fallbacks follow runtime availability.
/// * A **prologue-only definition** — a localparam or a declaration initializer
///   the body reads — took Verilog-AMS zero because the CFG had no definition of
///   it at all. The executable lowering now evaluates
///   [`HirModel::prologue_statements`](crate::canonical_ir::HirModel) into the
///   entry block. (W-F4b)
/// * An **event-controlled variable** was applied twice: the assignment pass
///   this plan keeps had already run the guard-folded event body into the
///   variable's slot, and the CFG applied it again on top of the leaf that reads
///   that slot, counting 2.0 where the shipped route counts 1.0. A read of one
///   is now the leaf itself, which is the `LoadVariable` the postfix route's own
///   read lowers to. (W-F4b)
/// * A **contribution-current probe** — `I(p, mid)` read inside another
///   contribution — was frozen by the MIR route and inlined and differentiated
///   through by the CFG route, so the two Jacobians were different matrices:
///   `native_device_stamps_internal_node_current_probe_alias_jacobian_without_fallback`
///   measured 4.5 against 2.5 on one entry.
///   [`CfgValueKind::ContributedCurrent`](crate::canonical_ir::CfgValueKind)
///   names the probe's endpoints canonically and the contribution it was taken
///   after;
///   [`CfgRuntimeBindings`](crate::native::cfg_program::CfgRuntimeBindings)
///   carries the translation to the `LoadCurrent(pair)` or summed
///   `LoadPriorCurrent(index)` that `lower_branch_access` chose — the same op,
///   the same order, the same signs — and a leaf's derivative is zero, which is
///   what frozen means. Pinned by
///   [`a_contribution_current_probe_reads_the_shipped_routes_storage`]. (W-F5)
///
/// # Why six red tests were not enough, and what was
///
/// That screen was empirical, and W-F4 showed the bound on what it was worth by
/// going looking for what the estate did not cover: a module-scope `real g =
/// 4.5;` and a `localparam` read from the body both computed a residual of 0.0
/// on this route, against 9.0 and 6.0 through MIR, and about twelve hundred
/// tests ran green with both silently wrong. Two more, found by asking, on top
/// of the six found by failing.
///
/// So the instrument that bounds the rest is a census, not a test suite, and
/// four of them stand behind this call:
///
/// * [`crate::native::cfg_mir_census`] walks both *built plans* through x64 over
///   the shipped forty-three at three biases, judging each entry against a
///   double-double reference: 43/43 within bound, `over_bound=0`,
///   `walker_disagreements=0`, `lost_entries=0`, and the only two modules it
///   cannot build are this route's two refusals.
/// * [`crate::native::cfg_census`] compares the CFG interpreter against x64 on
///   the CFG plan: 43/43 at `max_relative_deviation=0`.
/// * [`crate::native::code_identity`] measures the shipped corpus's emitted
///   machine code. The flip moved it, which is what a route change is *supposed*
///   to do, and its documentation carries the per-module reading that
///   re-baselined it — every module moved except the two the fallback names.
/// * A timing census measured what it costs, which is the one thing the other
///   three cannot say: 1.117, 1.089, 0.972, 0.887 and 0.876
///   times the shipped plan's evaluation on the five modules it timed, noise
///   included. It is free where it matters — the two largest models are the two
///   it is fastest on — and `asmesd`, the smallest, is the only one over unity.
///
/// # The postfix plan did not change, and that is checkable
///
/// [`build_model_plan_with_canonical_ir`], and every function it reaches, is
/// untouched by this lane and by W-F13a — it is the fallback above and the
/// reference side of the CFG-versus-MIR census, so a module that refuses
/// compiles to exactly the machine code it compiled to before.
/// `jit::plan_builder` is not in either diff.
pub(crate) fn build_default_model_plan(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<NativeModelPlan> {
    let (plan, refused) = build_default_model_plan_reported(model, artifact)?;
    if let Some(refused) = refused {
        // A route choice inside the compiler, with the same results either
        // way: nothing a deck's author can act on, so not a warning.
        log::debug!(
            "[JIT] Model '{}' takes the postfix plan: {} ({})",
            refused.module,
            refused.class.name(),
            refused.detail
        );
    }
    Ok(plan)
}

/// Address space reserved for the grouped-noise metadata's lowering thread:
/// the compiler's own reservation (`crate::compile_stack`), committed only as
/// it is touched.
#[cfg(not(target_arch = "wasm32"))]
const NOISE_METADATA_STACK_BYTES: usize = 256 * 1024 * 1024;

/// [`build_default_model_plan`], handing the refusal back instead of logging
/// it, so a test can pin which module fell back and on what class.
///
/// The fallback rebuilds the postfix plan rather than recovering the one the CFG
/// builder started from and threw away. That is one extra plan build, on the
/// refusal path only, once per module per process — the native cache in
/// [`crate::device`] keys on the module, so no model pays it twice — against a
/// constructor whose refusals stay a single `?` each.
pub(crate) fn build_default_model_plan_reported(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<(NativeModelPlan, Option<CfgPlanRefused>)> {
    // The grouped-noise metadata is its own canonical function, independent
    // of whichever route the evaluation takes, and on a large model lowering
    // it costs about what the rest of the plan does: so it is lowered beside
    // the plan where the platform has threads. Its thread recurses over the
    // same trees the caller's does, so it reserves the compiler's stack, and
    // it stops with the caller's run.
    #[cfg(not(target_arch = "wasm32"))]
    let (plan, metadata) = rspice_veriloga_runtime::loop_abort::with_current_hook(|hook| {
        std::thread::scope(|scope| {
            let metadata = std::thread::Builder::new()
                .name("rspice-veriloga-noise-metadata".to_owned())
                .stack_size(NOISE_METADATA_STACK_BYTES)
                .spawn_scoped(scope, || {
                    rspice_veriloga_runtime::loop_abort::with_hook(hook, || {
                        super::noise_metadata::build(model, artifact)
                    })
                });
            let plan = build_evaluation_plan(model, artifact);
            let metadata = match metadata {
                Ok(thread) => thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                Err(_) => super::noise_metadata::build(model, artifact),
            };
            (plan, metadata)
        })
    });
    #[cfg(target_arch = "wasm32")]
    let (plan, metadata) = (
        build_evaluation_plan(model, artifact),
        super::noise_metadata::build(model, artifact),
    );
    let (mut plan, refused) = plan?;
    (plan.noise.metadata, plan.noise.reads.metadata) = metadata;
    Ok((plan, refused))
}

/// The column each `ddt` and carried operator derivative of `scalarized`
/// differentiates along: the unknown of the derivative lane it was split from,
/// numbered as the interpreter numbers a Jacobian column, or the limiter
/// correction. A value whose lane no solver column leads gets no column, and
/// the lowering refuses it at a carried site
/// ([`UNTAGGED_PERIODIC_DERIVATIVE`]).
fn periodic_columns(
    model: &CompiledModel,
    mir: &MirModel,
    scalarized: &super::cfg_lanes::ScalarLanes,
    column_lanes: &ShippedColumnLanes,
    correction_lane: Option<usize>,
) -> PeriodicColumns {
    use crate::vm::{DerivativeColumn, PeriodicOperatorAxis as Axis, encode_derivative_column};

    let carried = model.periodic_derivative_slots().unwrap_or_default();
    // A periodic frame carries both idt and idtmod. Their tangents need the
    // lane's solver column even when the modulus is constant.
    let recorded = |kind: &CfgValueKind| {
        matches!(
            kind,
            CfgValueKind::DdtDerivative { .. } | CfgValueKind::IntegralDerivative { .. }
        )
    };
    let unknown = |axis| encode_derivative_column(DerivativeColumn::Unknown(axis));
    let mut lane_columns: HashMap<usize, f64> = (0..mir.nodes.len())
        .map(|node| (node, unknown(Axis::Node(node))))
        .collect();
    for branch in 0..model.branch_sources.len() {
        if let Some(lane) = column_lanes.lane(&ColumnAxis::Branch(branch)) {
            lane_columns.insert(lane, unknown(Axis::Branch(branch)));
        }
    }
    if let Some(lane) = correction_lane {
        lane_columns.insert(lane, encode_derivative_column(DerivativeColumn::Limiter));
    }
    PeriodicColumns::framed(
        carried,
        scalarized
            .operator_lanes()
            .iter()
            .filter(|(value, _)| recorded(&scalarized.function.value(*value).kind))
            .filter_map(|&(value, lane)| {
                Some((value, *lane_columns.get(&usize::try_from(lane).ok()?)?))
            })
            .collect(),
    )
}

/// The plan's evaluation, on the CFG route or the postfix fallback, with the
/// operator derivative, if any, it would evaluate under a periodic frame
/// without its column.
fn build_evaluation_plan(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> JitResult<(NativeModelPlan, Option<CfgPlanRefused>)> {
    let (mut plan, refused) = match build_model_plan_from_canonical_cfg(model, artifact) {
        // The postfix plan tags every carried derivative it lowers, so a CFG
        // plan that left one untagged hands the model over to it.
        Ok(built) if model.row_charges.is_none() => {
            match built.plan.untagged_carried_derivative(model) {
                None => (built.plan, None),
                Some(defect) => (
                    build_model_plan_with_canonical_ir(model, artifact)?,
                    Some(CfgPlanRefused {
                        module: model.name.to_string(),
                        class: CfgPlanRefusal::Lowering,
                        detail: format!(
                            "{:?} derivative at state slot {}: {UNTAGGED_PERIODIC_DERIVATIVE}",
                            defect.operator, defect.slot
                        ),
                    }),
                ),
            }
        }
        Ok(built) => (built.plan, None),
        // A routed model's contributions integrate their own charges through
        // the canonical rewrite, which the postfix plan, lowered from the
        // bytecode, has no spelling for.
        Err(refused) if model.row_charges.is_some() => return Err(refused.into()),
        Err(refused) => (
            build_model_plan_with_canonical_ir(model, artifact)?,
            Some(refused),
        ),
    };
    plan.periodic_frame_defect = plan.untagged_carried_derivative(model);
    Ok((plan, refused))
}

fn read_set(entries: &[PlanProgram], read: fn(&PlanProgram) -> &[usize]) -> Vec<Vec<usize>> {
    entries.iter().map(|entry| read(entry).to_vec()).collect()
}

fn read_set_rows(
    rows: &[Vec<PlanProgram>],
    read: fn(&PlanProgram) -> &[usize],
) -> Vec<Vec<Vec<usize>>> {
    rows.iter().map(|row| read_set(row, read)).collect()
}

fn read_set_optional(
    entries: &[Option<PlanProgram>],
    read: fn(&PlanProgram) -> &[usize],
) -> Vec<Vec<usize>> {
    entries
        .iter()
        .map(|entry| {
            entry
                .as_ref()
                .map_or_else(Vec::new, |entry| read(entry).to_vec())
        })
        .collect()
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::{
        CfgPlanRefusal, ShippedColumnLanes, build_default_model_plan_reported,
        build_model_plan_from_canonical_cfg,
    };
    use crate::canonical_ir::CanonicalIrArtifact;
    use crate::codegen::{ColumnAxis, CompiledModel};
    use crate::jit::model_plan::NativeModelPlan;
    use crate::jit::plan_builder::build_model_plan_with_canonical_ir;
    use crate::{CompilerOptions, VerilogACompiler};

    /// Angelov's optional series resistance, reduced to the two branches that
    /// make the numbering diverge.
    ///
    /// `V(a, b)` is contributed to twice, so MIR mints two branch-current
    /// unknowns for one branch while the solver gives it one column. Every
    /// solver column after it is then a different number from the MIR unknown
    /// that shares its ordinal.
    const REPEATED_POTENTIAL_CONTRIBUTION: &str = r#"
module cfg_repeated_potential_branch(a, b, c);
  inout a, b, c;
  electrical a, b, c;
  parameter real r = 0.05;
  parameter real l = 1.0e-9;
  parameter real rs = 0.25;
  analog begin
    V(a, b) <+ I(a, b) * r;
    V(a, b) <+ ddt(l * I(a, b));
    V(b, c) <+ I(b, c) * rs;
  end
endmodule
"#;

    /// A resistor, a capacitor and a thermal noise source: one module carrying
    /// all four kinds of value entry the flip decides between.
    const RESISTOR_WITH_CHARGE_AND_NOISE: &str = r#"
module cfg_default_plan(p, n);
  inout p, n;
  electrical p, n;
  parameter real r = 2.0;
  parameter real c = 1.0e-12;
  // An expression default, so `parameter_defaults` carries a program at all.
  parameter real g = 1.0 / r;
  analog begin
    I(p, n) <+ V(p, n) * g;
    I(p, n) <+ ddt(c * V(p, n));
    I(p, n) <+ white_noise(4.0 * 1.3806505e-23 * $temperature / r, "thermal");
  end
endmodule
"#;

    /// The guarded ddt reads a loop-carried value. The native CFG
    /// hoister can speculate two-arm merges but cannot move a loop out
    /// of the guard. Keep a real source fixture for the fallback route.
    const GUARDED_LOOP_OPERAND: &str = r#"
module cfg_plan_fallback(p, n);
  inout p, n;
  electrical p, n;
  parameter integer enabled=1;
  integer k;
  analog if (enabled) begin
    k=0;
    while (k<2 && k<V(p,n)) k=k+1;
    case (ddt(V(p, n)*k) > 0.0)
      1: I(p, n) <+ V(p, n);
      default: I(p, n) <+ 2.0 * V(p, n);
    endcase
  end
endmodule
"#;

    fn compile(source: &str) -> (CompiledModel, CanonicalIrArtifact) {
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile bytecode model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile canonical IR");
        (model, artifact)
    }

    #[test]
    fn postfix_third_derivatives_share_repeated_arithmetic_before_ssa() {
        use crate::jit::{expr::NativeOp, plan_program::PlanProgram, ssa::Program};
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(
                "module m(p,q); inout p,q; electrical p,q; real x;
                 analog begin x=V(p)+0.125*V(q)+ddt(V(p)-V(q));
                   I(p)<+ddx(ddx(pow(1.25+x,0.125+x),V(p)),V(p));
                 end endmodule",
                None,
            )
            .unwrap();
        let plan = build_model_plan_with_canonical_ir(&report.model, &report.canonical_ir).unwrap();
        assert!(plan.jacobians.iter().any(|row| !row.is_empty()));
        for p in plan.jacobians.iter().flatten() {
            let PlanProgram::Postfix(p) = p else {
                panic!("postfix entry")
            };
            let ops = p.ops();
            // Unfolding the tree cost over a million ops per derivative.
            assert!(ops.contains(&NativeOp::SaveTop));
            assert!(ops.len() < 32_768, "{} postfix ops", ops.len());
            let executable = Program::lower_executable(p).unwrap();
            assert!(
                executable
                    .instructions()
                    .iter()
                    .any(|i| matches!(i.op(), NativeOp::TangentProduct(_)))
            );
        }
    }

    #[test]
    fn dynamic_ddx_tangent_products_reach_both_executable_routes() {
        use crate::jit::{expr::NativeOp, plan_program::PlanProgram};

        let marked = |plan: &NativeModelPlan| {
            let product = |op| matches!(op, NativeOp::TangentProduct(_));
            plan.prelude
                .iter()
                .map(|p| &p.program)
                .chain(plan.jacobians.iter().flatten())
                .any(|entry| match entry {
                    PlanProgram::Postfix(p) => p.ops().iter().copied().any(product),
                    PlanProgram::Blocks(p) => {
                        p.ssa().instructions().iter().any(|i| product(i.op()))
                    }
                })
        };
        for (body, expected) in [
            ("I(a)<+ddx(V(a)*ddt(V(a)),V(a));", true),
            ("I(a)<+ddx(ddt(V(a))*ddt(V(a)),V(a));", true),
            ("x=V(a)+ddt(V(a)); I(a)<+ddx(x*x,V(a));", true),
            ("x=ddx(ddt(V(a)),V(a)); I(a)<+x*ddt(V(a));", false),
        ] {
            let (model, artifact) = compile(&format!(
                "module m(a); inout a; electrical a; real x; analog begin {body} end endmodule"
            ));
            let cfg = build_model_plan_from_canonical_cfg(&model, &artifact).unwrap();
            let postfix = build_model_plan_with_canonical_ir(&model, &artifact).unwrap();
            assert_eq!(marked(&cfg.plan), expected, "CFG {body}");
            assert_eq!(marked(&postfix), expected, "postfix {body}");
        }
    }

    /// BSIM-SOI's operating-point block in miniature. A `$strobe` makes the
    /// body a source evaluation, whose prelude publishes every name in every
    /// trial. `gm` is one of those names and nothing the trial solves reads
    /// it; `gd` is a conductance the trial stamps.
    #[test]
    fn a_ddx_only_the_operating_point_report_reads_is_not_checked_in_the_trial() {
        let (model, artifact) = compile(
            "module report_gm(d, g, s); inout d, g, s; electrical d, g, s;
             real ids, gm, gd;
             analog begin
               @(initial_step) $strobe(\"bias\");
               ids = 1.0e-3 * V(g, s) * V(d, s);
               gm = ddx(ids, V(g));
               gd = ddx(ids, V(d));
               I(d, s) <+ ids;
               I(g, s) <+ gd * V(g, s);
             end endmodule",
        );
        assert!(crate::jit::plan_builder::requires_source_evaluation(&model));
        let built = build_model_plan_from_canonical_cfg(&model, &artifact)
            .expect("the body has a canonical plan");
        assert_eq!(built.report.report_only_derivatives, 1);
        let prelude = built
            .plan
            .prelude
            .as_ref()
            .expect("a source evaluation publishes through a prelude");
        let crate::jit::plan_program::PlanProgram::Blocks(body) = &prelude.program else {
            panic!("a canonical prelude is a block program");
        };
        let checked = body
            .ssa()
            .instructions()
            .iter()
            .filter(|instruction| {
                matches!(instruction.op(), crate::jit::expr::NativeOp::CheckedValue)
            })
            .count();
        assert_eq!(checked, 1, "only the stamped conductance's ddx is checked");
    }

    #[test]
    fn switch_branch_kind_does_not_require_eager_observable_assignments() {
        let (model, artifact) = compile(
            "module switch_readback(p); inout p; electrical p; real seen;
             analog begin seen=exp(V(p));
             if (V(p)>0) V(p)<+seen; else I(p)<+seen;
             end endmodule",
        );
        assert_eq!(model.switch_branch_variables.len(), 1);
        assert_eq!(model.event_state_variables, model.switch_branch_variables);
        let plan = build_model_plan_from_canonical_cfg(&model, &artifact)
            .expect("switch branches have a canonical plan");
        assert_eq!(
            plan.plan.assignment_coverage,
            crate::jit::model_plan::NativeAssignmentCoverage::CfgPlanReads,
            "branch-kind storage is not a procedural event body"
        );
    }

    #[test]
    fn switch_branch_candidates_use_canonical_publication() {
        let (model, artifact) = compile(
            "module switch_candidates(p); inout p; electrical p;
             analog begin if (V(p)>0) V(p)<+2; else I(p)<+0.5*V(p);
             end endmodule",
        );
        assert_eq!(model.switch_branch_variables.len(), 1);
        let plan = build_model_plan_from_canonical_cfg(&model, &artifact)
            .expect("switch candidates have a canonical plan")
            .plan;
        assert!(plan.prelude.is_some());
        assert!(
            plan.assignments.is_empty(),
            "the equation body can publish branch-kind candidates without assignment replay"
        );
    }

    #[test]
    fn switch_candidate_over_a_port_current_uses_available_solver_storage() {
        let (model, artifact) = compile(
            "module switch_current(p,q,n); inout p,q,n; electrical p,q,n;
             analog begin I(q,n)<+V(q,n);
             if (I(<q>)>0) V(p,n)<+2; else I(p,n)<+0.5*V(p,n);
             end endmodule",
        );
        assert_eq!(model.switch_branch_variables.len(), 1);
        let (plan, refused) = build_default_model_plan_reported(&model, &artifact)
            .expect("the port sensor is available before residual evaluation");
        assert!(refused.is_none(), "{refused:?}");
        let program = plan
            .prelude
            .as_ref()
            .expect("candidate publication requires a prelude");
        let reads = &program.program;
        assert!(reads.current_pair_dependencies().is_empty());
        assert!(reads.prior_current_dependencies().is_empty());
        let crate::jit::plan_program::PlanProgram::Blocks(body) = reads else {
            panic!("canonical candidate publication requires a block program");
        };
        assert!(
            body.ssa().instructions().iter().any(|instruction| matches!(
                instruction.op(),
                crate::jit::expr::NativeOp::LoadVoltage {
                    pos: crate::jit::expr::VoltageNode::Internal(1),
                    ..
                }
            )),
            "the port sensor is carried in the second internal MNA unknown"
        );
        plan.validate_shape(&model).unwrap();
    }

    #[test]
    fn procedural_events_with_switch_branches_keep_eager_observations() {
        let (model, artifact) = compile(
            "module event_switch(p); inout p; electrical p; real count,seen;
             analog begin @(initial_step) count=count+1;
             seen=count+V(p);
             if (V(p)>0) V(p)<+seen; else I(p)<+seen;
             end endmodule",
        );
        assert!(!model.switch_branch_variables.is_empty());
        assert!(model.event_state_variables.len() > model.switch_branch_variables.len());
        let plan = build_model_plan_from_canonical_cfg(&model, &artifact)
            .expect("event and switch branches have a canonical plan");
        assert_eq!(
            plan.plan.assignment_coverage,
            crate::jit::model_plan::NativeAssignmentCoverage::ObservableVariables
        );
    }

    #[test]
    fn retained_dynamic_array_candidates_use_canonical_publication() {
        let runtime = VerilogACompiler::default()
            .compile_runtime(
                "module retained_array(p,q); inout p,q; electrical p,q;
             real x,a[0:1]; integer k; parameter integer slot=1;
             analog begin a[slot]=exp(V(p)*V(q));
             for(k=0;k<3;k=k+1) a[slot]=ddx(a[slot],V(p));
             x=a[slot]; I(p)<+x; end endmodule",
                None,
            )
            .unwrap();
        let plan = build_model_plan_from_canonical_cfg(&runtime.model, &runtime.canonical_ir);
        assert!(
            plan.is_ok(),
            "state={:?}, inputs={:?}: {plan:?}",
            runtime.model.event_state_variables,
            runtime.model.evaluation_input_variables
        );
    }

    #[test]
    fn analog_event_block_programs_execute_and_restore_detector_history() {
        use crate::device::VerilogADevice;
        use crate::jit::expr::NativeOp;
        use crate::jit::plan_program::PlanProgram;

        // An event's count acts from the point after the one that finds it,
        // which solves its left limit; `last_crossing` is a value.
        for (expression, operation, expected) in [
            (
                "@(cross(x,1,1n,1p,1)) y=y+1;",
                NativeOp::CrossState(0),
                [0.0, 0.0, 1.0, 1.0],
            ),
            (
                "@(cross(x,-1,1n,1p,1)) y=y+1;",
                NativeOp::CrossState(0),
                [0.0, 0.0, 0.0, 1.0],
            ),
            (
                "@(cross(x,1,1n,1p,0)) y=y+1;",
                NativeOp::CrossState(0),
                [0.0; 4],
            ),
            (
                "@(above(x,1n,1p,1)) y=y+1;",
                NativeOp::AboveState(0),
                [0.0, 0.0, 1.0, 1.0],
            ),
            (
                "@(above(x,1n,1p,0)) y=y+1;",
                NativeOp::AboveState(0),
                [0.0; 4],
            ),
            (
                "@(timer(0.5,0.5,1n,1)) y=y+1;",
                NativeOp::TimerState(0),
                [0.0, 0.0, 1.0, 1.0],
            ),
            (
                "@(timer(0.5,0.5,1n,0)) y=y+1;",
                NativeOp::TimerState(0),
                [0.0; 4],
            ),
            (
                "y=last_crossing(x,1);",
                NativeOp::LastCrossingState(0),
                [-1.0, 0.25, 0.25, 0.875],
            ),
        ] {
            let source = format!(
                "module native_events(p,n); inout p,n; electrical p,n; real x,y;
                 analog begin x=V(p,n); {expression} I(p,n)<+y; end endmodule"
            );
            let report = VerilogACompiler::default()
                .compile_runtime(&source, None)
                .unwrap();
            let (plan, refusal) =
                build_default_model_plan_reported(&report.model, &report.canonical_ir).unwrap();
            assert!(refusal.is_none(), "{expression}: {refusal:?}");
            plan.validate_shape(&report.model).unwrap();
            let PlanProgram::Blocks(program) = &plan.prelude.as_ref().unwrap().program else {
                panic!("{expression} must execute in the canonical block prelude");
            };
            assert_eq!(
                program
                    .ssa()
                    .instructions()
                    .iter()
                    .filter(|instruction| instruction.op() == operation)
                    .count(),
                1,
                "{expression}: each detector executes once per evaluation"
            );
            let new_device = || {
                let device = VerilogADevice::try_new_with_canonical_ir(
                    "EVENTS",
                    report.model.clone(),
                    &report.canonical_ir,
                    &[1, 0],
                )
                .unwrap();
                assert!(device.is_using_native());
                device
            };
            let mut device = new_device();
            device.try_begin_analysis(2).unwrap();
            let mut previous_time = 0.0;
            for (index, (time, voltage)) in [(0.0, -1.0), (0.5, 1.0), (0.75, -1.0), (1.0, 1.0)]
                .into_iter()
                .enumerate()
            {
                let accepted = (index > 0).then(|| device.checkpoint_state().unwrap());
                for attempt in 0..2 {
                    device.set_timestep(time - previous_time);
                    device.set_time(time);
                    device.update_voltages(&[voltage]);
                    // Newton re-evaluation must not consume the occurrence or
                    // advance accepted interpolation/timer history.
                    for _ in 0..2 {
                        let current = device.try_evaluate().unwrap()[0];
                        assert!(
                            (current - expected[index]).abs() < 1e-12,
                            "{expression} at {time}, attempt {attempt}: {current} != {}",
                            expected[index]
                        );
                    }
                    if attempt == 0 {
                        if let Some(accepted) = &accepted {
                            device.validate_checkpoint_state(accepted).unwrap();
                            device.apply_validated_checkpoint_state(accepted);
                        }
                    }
                }
                device.try_advance_state().unwrap();
                if index == 2 {
                    // Construct a fresh device and continue from accepted
                    // semantic state, including the earlier crossing time.
                    let accepted = device.checkpoint_state().unwrap();
                    device = new_device();
                    device.validate_checkpoint_state(&accepted).unwrap();
                    device.apply_validated_checkpoint_state(&accepted);
                }
                previous_time = time;
            }
        }
    }

    #[test]
    fn inactive_integrator_arms_do_not_publish_zero_frequency_poles() {
        use crate::device::VerilogADevice;

        for body in [
            "I(p)<+ (on ? idt(V(p),0) : 0);",
            "if(on) x=idt(V(p),0); else x=0; I(p)<+x;",
            "x=on ? idt(V(p),0) : 0; I(p)<+x;",
            "I(p)<+ (!on ? 0 : idtmod(V(p),0.25,1));",
            "I(p)<+ (on ? ddt(idt(V(p),0)) : 0);",
        ] {
            let source = format!(
                "module gated(p); inout p; electrical p; real x; parameter integer on=0;
                 analog begin {body} end endmodule"
            );
            let (model, artifact) = compile(&source);
            let (_, refusal) = build_default_model_plan_reported(&model, &artifact).unwrap();
            assert!(refusal.is_none(), "{body}: {refusal:?}");
            for on in [false, true] {
                let mut device = VerilogADevice::try_new_with_canonical_ir(
                    "GATE",
                    model.clone(),
                    &artifact,
                    &[1],
                )
                .unwrap();
                assert!(device.is_using_native());
                assert!(device.set_parameter("on", f64::from(on)));
                device.try_begin_analysis(1).unwrap();
                let signal = device.try_small_signal_model(&[0.]).unwrap();
                let dc = signal.stamp(0., |_, _, g, b| assert_eq!((g, b), (0., 0.), "{body}"));
                if on {
                    let error = dc.unwrap_err();
                    assert!(
                        error.to_string().contains("zero frequency"),
                        "{body}: {error}"
                    );
                } else {
                    dc.unwrap();
                }
            }
        }
    }

    #[test]
    fn fixed_integrator_guards_protect_invalid_operands_in_both_plans() {
        for body in [
            "I(p)<+ (on ? idtmod(V(p),0.25,m) : 0);",
            "I(p)<+ (!on ? 0 : idt(sqrt(V(p)),0));",
            "x=on>0 ? ddt(sqrt(V(p))) : 0; I(p)<+x;",
            "I(p)<+ (on && rev>0 ? idtmod(V(p),0.25,m) : 0);",
            "I(p)<+ ((on & 1)!=0 ? idtmod(V(p),0.25,m) : 0);",
            "I(p)<+ (on+1==2 ? idtmod(V(p),0.25,m) : 0);",
            r#"I(p)<+ (analysis("tran") || on ? idtmod(V(p),0.25,m) : 3.0);"#,
            "I(p)<+ (!$port_connected(p) || on ? idtmod(V(p),0.25,m) : 3.0);",
            "I(p)<+ (on ? idtmod(rev ? V(p) : -V(p),0.25,m) : 0);",
            "if(on) begin if(rev) x=V(p); else x=-V(p);
             y=idtmod(x,0.25,m); end else y=0; I(p)<+y;",
            "if(on && rev>0) y=idtmod(V(p),0.25,m); else y=0; I(p)<+y;",
        ] {
            check_fixed_integrator_guard(body, "", true);
        }
    }

    #[test]
    fn unrelated_writes_do_not_enable_disabled_integrators() {
        let counter = "parameter integer n=3; integer i;";
        let array = "parameter integer idx=0; real a[0:1];";
        for (declarations, body) in [
            (
                counter,
                "x=0; if(on) begin for(i=0;i<n;i=i+1) x=x+V(p);
             y=idtmod(V(p),0.25,m); end else y=0; I(p)<+x+y;",
            ),
            (
                counter,
                "x=0; if(on) begin for(i=0;i<n;i=i+1) x=x+V(p);
             y=idtmod(x,0.25,m); end else y=0; I(p)<+y;",
            ),
            (
                array,
                "if(on) begin a[idx]=V(p); y=idtmod(a[idx],0.25,m); end else y=0; I(p)<+y;",
            ),
            (
                array,
                "a[idx]=0; if(on) a[idx]=idtmod(V(p),0.25,m); I(p)<+a[idx];",
            ),
            (
                "",
                r#"if(on) begin $strobe("hello"); y=idtmod(V(p),0.25,m); end else y=0; I(p)<+y;"#,
            ),
            (
                "",
                "if(on) begin if(rev) y=idtmod(V(p),0.25,m); else y=0; end else y=0; I(p)<+y;",
            ),
        ] {
            check_fixed_integrator_guard(body, declarations, false);
        }
    }

    fn check_fixed_integrator_guard(body: &str, declarations: &str, require_cfg: bool) {
        use crate::device::VerilogADevice;

        for tail in ["", r#"I(q)<+$limit(V(q),"pnjlim",0.026,0.65);"#] {
            let (model, artifact) = compile(&format!(
                "module gated(p,q); inout p,q; electrical p,q; real x,y;
                     parameter integer on=0,rev=1; parameter real m=0; {declarations}
                     analog begin {body} {tail} end endmodule"
            ));
            let (_, refusal) = build_default_model_plan_reported(&model, &artifact).unwrap();
            if require_cfg || !tail.is_empty() {
                assert_eq!(refusal.is_some(), !tail.is_empty(), "{body}: {refusal:?}");
            }
            for on in [false, true] {
                let mut device = VerilogADevice::try_new_with_canonical_ir(
                    "GATE",
                    model.clone(),
                    &artifact,
                    &[1, 2],
                )
                .unwrap();
                assert!(device.is_using_native());
                assert!(device.set_parameter("on", f64::from(on)));
                device.try_begin_analysis(1).unwrap();
                let result = device.try_small_signal_model(&[-1., 0.]);
                assert_eq!(
                    result.is_err(),
                    on,
                    "{body} {tail}, on={on}: {:?}",
                    result.err()
                );
            }
        }
    }

    #[test]
    fn guarded_ddt_jacobians_reuse_the_hoisted_primal() {
        use crate::jit::expr::{FramedOperator, NativeOp};
        use crate::jit::plan_program::PlanProgram;

        for statement in [
            "if (enabled) I(p,n) <+ ddt(2.0*V(p,n)*V(p,n));",
            "if (enabled) begin if (nested) I(p,n) <+ ddt(2.0*V(p,n)*V(p,n)); end",
            "if (enabled) begin I(p,n) <+ ddt(2.0*V(p,n)*V(p,n)); I(p,n) <+ ddt(3.0*V(p,n)); end",
        ] {
            let source = format!(
                "module guarded(p,n); inout p,n; electrical p,n;
                 parameter integer enabled=1, nested=1;
                 analog begin {statement} end endmodule"
            );
            let report = VerilogACompiler::default()
                .compile_runtime(&source, None)
                .unwrap();
            let (plan, refusal) =
                build_default_model_plan_reported(&report.model, &report.canonical_ir).unwrap();
            assert!(refusal.is_none(), "{statement}: {refusal:?}");
            assert!(plan.prelude_slot_count() > 0, "{statement}");
            plan.validate_shape(&report.model).unwrap();
            let PlanProgram::Blocks(program) = &plan.prelude.as_ref().unwrap().program else {
                panic!("guarded operators require a CFG prelude");
            };
            let instructions = program.ssa().instructions();
            let primals: Vec<_> = instructions
                .iter()
                .filter(|instruction| matches!(instruction.op(), NativeOp::DdtState(_)))
                .collect();
            assert_eq!(primals.len(), statement.matches("ddt(").count());
            let tangents: Vec<_> = instructions
                .iter()
                .filter_map(|instruction| match instruction.op() {
                    NativeOp::FramedDerivative {
                        operator: FramedOperator::Ddt,
                        slot,
                    } => Some((instruction, slot)),
                    _ => None,
                })
                .collect();
            assert!(!tangents.is_empty());
            for (tangent, slot) in tangents {
                let primal = primals
                    .iter()
                    .find(|instruction| instruction.op() == NativeOp::DdtState(slot))
                    .expect("each tangent shares its primal's state record");
                assert_eq!(tangent.operands()[0], primal.result());
            }
        }
    }

    /// A `ddt` under a parameter guard whose operand is merged by an `if`,
    /// `else if` chain or `case` takes the CFG plan, each merge carried as the
    /// select the shipped route computes, and its record advances once.
    #[test]
    fn a_guarded_ddt_reads_a_two_arm_merge_as_a_select() {
        use crate::jit::expr::NativeOp;
        use crate::jit::plan_program::PlanProgram;

        let admitted = [
            (
                "if (enabled) begin if (V(p,n) > 0.0) q = V(p,n)*V(p,n); else q = 3.0*V(p,n); \
              I(p,n) <+ ddt(q); end",
                1,
            ),
            (
                "if (enabled) begin if (mode == 1) q = V(p,n); else if (mode == 2) q = 2.0*V(p,n); \
              else q = exp(V(p,n)); I(p,n) <+ ddt(q); end",
                2,
            ),
            (
                "if (enabled) begin if (mode == 1) q = V(p,n); I(p,n) <+ ddt(q); end",
                1,
            ),
            (
                "if (enabled) begin case (mode) 1: q = V(p,n); 2: q = 2.0*V(p,n); default: q = 3.0; \
              endcase I(p,n) <+ ddt(q); end",
                2,
            ),
            (
                "if (enabled) begin if (mode == 1 && V(p,n) > 0.0) q = V(p,n); else q = 2.0*V(p,n); \
              I(p,n) <+ ddt(q); end",
                1,
            ),
        ];
        for (statement, selects) in admitted {
            let source = format!(
                "module merged(p,n); inout p,n; electrical p,n; real q;
                 parameter integer enabled=1, mode=2;
                 analog begin q = 0.5*V(p,n); {statement} end endmodule"
            );
            let report = VerilogACompiler::default()
                .compile_runtime(&source, None)
                .unwrap();
            let (plan, refusal) =
                build_default_model_plan_reported(&report.model, &report.canonical_ir).unwrap();
            assert!(refusal.is_none(), "{statement}: {refusal:?}");
            plan.validate_shape(&report.model).unwrap();
            let PlanProgram::Blocks(program) = &plan.prelude.as_ref().unwrap().program else {
                panic!("guarded operators require a CFG prelude");
            };
            let instructions = program.ssa().instructions();
            assert_eq!(
                instructions
                    .iter()
                    .filter(|instruction| matches!(instruction.op(), NativeOp::DdtState(_)))
                    .count(),
                1,
                "{statement}: the record advances once"
            );
            assert!(
                instructions
                    .iter()
                    .filter(|instruction| instruction.op() == NativeOp::IfElse)
                    .count()
                    >= selects,
                "{statement}: each merge the hoisted operand reads is a select"
            );
        }
    }

    #[test]
    fn nested_mathematical_derivatives_take_the_cfg_plan() {
        for expression in [
            "max(V(p,n),sqrt(V(q,n)))",
            "sin(V(p,n))",
            "pow(V(p,n),3.5)",
            "(2.0+V(p,n))/(1.0+V(p,n))",
            "hypot(V(p,n),2.0)",
            "atan2(V(p,n),2.0)",
        ] {
            let report = VerilogACompiler::default().compile_runtime(&format!(
                "module nested_math(p,q,n); inout p,q,n; electrical p,q,n; analog I(p,n)<+ddx(ddx({expression},V(p,n)),V(p,n)); endmodule"
            ), None).unwrap();
            build_model_plan_from_canonical_cfg(&report.model, &report.canonical_ir)
                .unwrap_or_else(|error| panic!("{expression}: {error:?}"));
            let (plan, refusal) =
                build_default_model_plan_reported(&report.model, &report.canonical_ir).unwrap();
            assert!(refusal.is_none(), "{expression}: {refusal:?}");
            plan.validate_shape(&report.model).unwrap();
        }
    }

    /// Every lane of a derivative reads the roots, exponentials and constants
    /// of the value it derives.
    #[test]
    fn a_prelude_computes_once_what_derivatives_share() {
        use crate::jit::expr::{NativeOp, UnaryMathOp};
        use crate::jit::plan_program::PlanProgram;
        let report = VerilogACompiler::default()
            .compile_runtime(
                "module shared(p,n,c); inout p,n,c; electrical p,n,c;
                 real root, gain; analog begin
                   root=sqrt(1.0+V(p,n)*V(p,n)+V(c,n)*V(c,n));
                   gain=exp(V(c,n)*V(p,n));
                   I(p,n)<+gain*root/(2.0+root); I(c,n)<+2.0*gain/root;
                 end endmodule",
                None,
            )
            .unwrap();
        let (plan, refusal) =
            build_default_model_plan_reported(&report.model, &report.canonical_ir).unwrap();
        assert!(refusal.is_none(), "{refusal:?}");
        let PlanProgram::Blocks(program) = &plan.prelude.as_ref().unwrap().program else {
            panic!("a CFG prelude");
        };
        let program = program.ssa();
        let count = |op| {
            let instructions = program.instructions().iter();
            instructions
                .filter(|instruction| instruction.op() == op)
                .count()
        };
        assert_eq!(count(NativeOp::Sqrt), 1);
        assert_eq!(count(NativeOp::UnaryMath(UnaryMathOp::Exp)), 1);
        // A program that publishes returns a constant of its own.
        let mut constants = program
            .instructions()
            .iter()
            .filter(|instruction| instruction.result() != program.result())
            .filter_map(|instruction| match instruction.op() {
                NativeOp::Const(value) => Some(value.to_bits()),
                _ => None,
            })
            .collect::<Vec<_>>();
        let written = constants.len();
        constants.sort_unstable();
        constants.dedup();
        assert_eq!(written, constants.len());
    }

    #[test]
    fn shared_circular_integrators_take_the_cfg_plan() {
        let report = VerilogACompiler::default()
            .compile_runtime(
                "module circular(p,n,m); inout p,n,m; electrical p,n,m;
                 real phase; analog begin
                   phase=idtmod(V(p,n),5.0,V(m,n),0.25);
                   I(p,n)<+phase; I(m,n)<+2.0*phase;
                 end endmodule",
                None,
            )
            .unwrap();
        let (plan, refusal) =
            build_default_model_plan_reported(&report.model, &report.canonical_ir).unwrap();
        assert!(refusal.is_none(), "{refusal:?}");
        assert!(plan.prelude_slot_count() > 0);
        plan.validate_shape(&report.model).unwrap();
    }

    fn forms(plan: &NativeModelPlan) -> Vec<(&'static str, &'static str)> {
        let mut forms = Vec::new();
        for entry in &plan.stamp_values {
            forms.push(("stamp_values", entry.borrow().form_name()));
        }
        for entry in plan.jacobians.iter().flatten() {
            forms.push(("jacobians", entry.borrow().form_name()));
        }
        for entry in plan.reactive_jacobians.iter().flatten() {
            forms.push(("reactive_jacobians", entry.borrow().form_name()));
        }
        for entry in &plan.noise_psd {
            forms.push(("noise_psd", entry.borrow().form_name()));
        }
        for entry in plan.noise_exponents.iter().flatten() {
            forms.push(("noise_exponents", entry.borrow().form_name()));
        }
        for entry in plan.parameter_defaults.iter().flatten() {
            forms.push(("parameter_defaults", entry.borrow().form_name()));
        }
        for entry in plan.static_conditions.iter().flatten() {
            forms.push(("static_conditions", entry.borrow().form_name()));
        }
        forms
    }

    /// A branch written twice must not shift the next branch's column.
    ///
    /// Canonical and runtime tables both allocate one current per physical
    /// branch; repeated contribution sites do not consume derivative columns.
    #[test]
    fn a_branch_contributed_to_twice_does_not_shift_the_next_branchs_column() {
        let (model, artifact) = compile(REPEATED_POTENTIAL_CONTRIBUTION);
        assert_eq!(
            artifact.mir.branch_unknowns.len(),
            2,
            "MIR allocates one unknown per physical branch"
        );
        assert_eq!(
            model.branch_sources.len(),
            2,
            "the solver gives each physical branch one column"
        );

        let lanes = ShippedColumnLanes::build(&model, &artifact.mir).expect("shipped column lanes");
        let nodes = artifact.mir.nodes.len();
        assert_eq!(lanes.lane(&ColumnAxis::Branch(0)), Some(nodes));
        assert_eq!(
            lanes.lane(&ColumnAxis::Branch(1)),
            Some(nodes + 1),
            "the second physical branch has the second MIR current column"
        );

        let plan =
            build_model_plan_from_canonical_cfg(&model, &artifact).expect("the CFG plan builds");
        assert!(
            plan.report.structural_zeros.is_empty(),
            "every column of this module is a derivative the CFG route holds: {:?}",
            plan.report.structural_zeros
        );
    }

    /// The flip, stated as the shape of the plan production builds: the CFG
    /// route owns the residual, both Jacobians and the noise magnitudes; the
    /// MIR route owns the parameter defaults and the static conditions, which
    /// the CFG does not carry at all.
    #[test]
    fn the_cfg_route_takes_every_value_entry_it_carries() {
        let (model, artifact) = compile(RESISTOR_WITH_CHARGE_AND_NOISE);
        let (plan, refused) =
            build_default_model_plan_reported(&model, &artifact).expect("the default plan builds");
        assert!(
            refused.is_none(),
            "a resistor with a charge and a noise source is not a module the CFG route refuses: \
             {refused:?}"
        );

        // Not vacuous: the module really does carry an entry of each kind.
        // Its three statements write one branch, so they are one equation.
        assert_eq!(plan.stamp_values.len(), 1);
        assert!(plan.jacobians.iter().flatten().count() > 0);
        assert!(plan.reactive_jacobians.iter().flatten().count() > 0);
        assert_eq!(plan.noise_psd.len(), 1);
        assert!(plan.parameter_defaults.iter().flatten().count() > 0);

        for (field, form) in forms(&plan) {
            let expected = match field {
                "stamp_values" | "jacobians" | "reactive_jacobians" | "noise_psd"
                | "noise_exponents" => "block",
                // Parameter defaults and static conditions, which the CFG does
                // not carry: a default is evaluated once before any body runs,
                // from a MIR expression with no CFG counterpart.
                _ => "postfix",
            };
            assert_eq!(
                form, expected,
                "the default plan's {field} entries are {expected} programs"
            );
        }
    }

    // Shot-noise power reads the solved branch current in both plans.
    #[test]
    fn a_noise_magnitude_over_a_flow_source_reads_its_solver_unknown() {
        let source = r#"
module cfg_noise_current_probe(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ V(p, n) * 2.0e-3 + white_noise(abs(I(p, n)) * 4.0, "shot");
  end
endmodule
"#;
        let (model, artifact) = compile(source);
        let shipped =
            build_model_plan_with_canonical_ir(&model, &artifact).expect("the shipped plan builds");
        let cfg = build_model_plan_from_canonical_cfg(&model, &artifact)
            .expect("the CFG plan builds")
            .plan;

        assert_eq!(
            shipped.noise_psd.len(),
            1,
            "the module has one noise source"
        );
        assert_eq!(cfg.noise_psd.len(), 1);

        assert_eq!(model.internal_state_nodes.len(), 1);
        for plan in [&shipped, &cfg] {
            assert!(plan.current_dependencies.noise_psd[0].is_empty());
            assert!(plan.current_dependencies.noise_psd_prior_currents[0].is_empty());
        }
    }

    #[test]
    fn a_case_selector_pairs_its_history_for_the_cfg_route() {
        let (model, artifact) = compile(
            "module selector(p,n); inout p,n; electrical p,n;
             analog case (ddt(V(p,n))>0.0)
                 1: I(p,n)<+V(p,n);
                 0: I(p,n)<+2.0*V(p,n);
             endcase endmodule",
        );
        let (plan, refused) = build_default_model_plan_reported(&model, &artifact).unwrap();
        assert!(refused.is_none(), "{refused:?}");
        assert_eq!(plan.stamp_values[0].borrow().form_name(), "block");
    }

    /// A module the CFG route refuses takes the postfix plan whole — every
    /// field, not the fields that happened to lower — and says which class
    /// refused it.
    #[test]
    fn a_module_the_cfg_route_refuses_takes_the_postfix_plan_whole() {
        let (model, artifact) = compile(GUARDED_LOOP_OPERAND);
        let (plan, refused) =
            build_default_model_plan_reported(&model, &artifact).expect("the default plan builds");
        let refused = refused.expect("a guarded ddt cannot speculate a loop-carried value");
        assert_eq!(refused.class, CfgPlanRefusal::Lowering);
        assert_eq!(refused.module, "cfg_plan_fallback");

        for (field, form) in forms(&plan) {
            assert_eq!(
                form, "postfix",
                "a refused module's {field} entries come from the postfix plan"
            );
        }

        // The fallback is the postfix plan, not a plan that resembles it: the
        // same constructor, over the same artifact, produces the same shape.
        let postfix = build_model_plan_with_canonical_ir(&model, &artifact)
            .expect("the postfix plan builds for a module the CFG route refuses");
        assert_eq!(forms(&plan), forms(&postfix));
        assert_eq!(
            plan.current_dependencies.stamp_values,
            postfix.current_dependencies.stamp_values,
        );
        assert_eq!(
            plan.current_dependencies.jacobians,
            postfix.current_dependencies.jacobians,
        );
    }

    /// Both coordinates depend on the probe, so both tangents must survive.
    #[test]
    fn hypot_with_two_dependent_operands_takes_the_cfg_plan() {
        let source = r#"
module cfg_plan_no_rule(p, n);
  inout p, n;
  electrical p, n;
  analog I(p, n) <+ ddx(hypot(2.0 * V(p, n), V(p, n) + 3.0), V(p, n));
endmodule
"#;
        let (model, artifact) = compile(source);
        let (plan, refused) =
            build_default_model_plan_reported(&model, &artifact).expect("the default plan builds");
        assert!(refused.is_none(), "{refused:?}");
        plan.validate_shape(&model).unwrap();
    }

    /// A construct that *was* a known divergence and no longer is takes the CFG
    /// route, and takes it for the values the route owns.
    ///
    /// The pin every closed entry moved to as it came off the divergence
    /// screen, which is why there is no screen left. Refusing one of these
    /// again — by reinstating one, or by a lowering change that makes the
    /// construct unbuildable —
    /// fails here rather than passing quietly as a fallback, which is the only
    /// way a closed divergence can regress without being noticed.
    ///
    /// The *numbers* these modules produce are pinned where the divergence was
    /// found, against the executed device: `$port_connected` by
    /// `port_connected_reflects_omitted_trailing_terminal` in `device_eval`,
    /// `$simparam` by
    /// `native_device_with_canonical_ir_executes_simparam_current_without_fallback`
    /// in `native_contract`. This test pins the route; those pin the value.
    #[test]
    fn a_closed_divergence_takes_the_cfg_route() {
        let cases: &[(&str, &str)] = &[
            (
                "port-connected",
                r#"
module cfg_closed_port(p, n, opt);
  inout p, n, opt;
  electrical p, n, opt;
  analog I(p, n) <+ ($port_connected(opt) ? 10.0 : 1.0) * V(p, n);
endmodule
"#,
            ),
            (
                "simparam-with-fallback",
                r#"
module cfg_closed_simparam(p, n);
  inout p, n;
  electrical p, n;
  analog I(p, n) <+ $simparam("gmin", 1.0e-15) * V(p, n);
endmodule
"#,
            ),
            (
                "simparam-without-fallback",
                r#"
module cfg_closed_simparam_bare(p, n);
  inout p, n;
  electrical p, n;
  analog I(p, n) <+ $simparam("gmin") * V(p, n);
endmodule
"#,
            ),
            // The three prologue shapes W-F4 measured and W-F4b closed. The
            // numbers they produce are pinned by
            // [`the_prologue_reaches_a_body_read`]; this pins that they build
            // at all, which is what a reinstated screen would break.
            (
                "array-initializer",
                r#"
module cfg_div_array(p, n);
  inout p, n;
  electrical p, n;
  real c[0:1] = '{0.5e-3, 1.5e-3};
  analog I(p, n) <+ (c[0] + c[1]) * V(p, n);
endmodule
"#,
            ),
            (
                "scalar-initializer",
                r#"
module cfg_div_scalar_init(p, n);
  inout p, n;
  electrical p, n;
  real g = 4.5;
  analog I(p, n) <+ g * V(p, n);
endmodule
"#,
            ),
            (
                "localparam",
                r#"
module cfg_div_localparam(p, n);
  inout p, n;
  electrical p, n;
  localparam real k = 3.0;
  real g;
  analog begin
    g = k;
    I(p, n) <+ g * V(p, n);
  end
endmodule
"#,
            ),
            // The event-controlled variable W-F4 measured at 2.0 against 1.0.
            // Its number is pinned by
            // `event_semantics::checkpoint_before_acceptance_excludes_step_event_variable_candidates`,
            // which runs the shipped route; this pins that the CFG route builds
            // the module rather than falling it back.
            (
                "event-controlled-variable",
                r#"
module cfg_div_event(p, n);
  inout p, n;
  electrical p, n;
  real count;
  analog begin
    @(initial_step("tran")) count = count + 1.0;
    I(p, n) <+ count;
  end
endmodule
"#,
            ),
            // A guarded contribution, which mints a `__guard1` snapshot. The
            // screen that used to name a prologue-only definition by variable
            // read that snapshot as one and refused sixteen of the estate's
            // modules over it; the prologue is now a list the analyzer records
            // rather than a set inferred from assignment targets, so a
            // synthesized name cannot be mistaken for one.
            (
                "guarded-contribution",
                r#"
module cfg_closed_guard(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    if (V(p, n) > 1.0)
      I(p, n) <+ 2.0 * V(p, n);
    else
      I(p, n) <+ V(p, n);
  end
endmodule
"#,
            ),
            // The contribution-current probe, in each of the four shapes the
            // estate had of it. Their storage is pinned by
            // [`a_contribution_current_probe_reads_the_shipped_route_s_storage`]
            // and their numbers by the `native_contract` device tests, which
            // run the plan production builds.
            (
                "current-probe-terminal-pair",
                r#"
module cfg_closed_current_probe(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ V(p, n);
    I(p, n) <+ I(p, n) * 0.1;
  end
endmodule
"#,
            ),
            (
                "current-probe-internal-node",
                r#"
module cfg_closed_internal_current_probe(p, n);
  inout p, n;
  electrical p, n;
  electrical mid;
  analog begin
    I(p, mid) <+ V(p, mid);
    I(p) <+ I(p, mid) * V(p);
  end
endmodule
"#,
            ),
            (
                "current-probe-named-branch",
                r#"
module cfg_closed_named_current_probe(p, n);
  inout p, n;
  electrical p, n, sense_node;
  branch (sense_node) sense;
  analog begin
    I(sense) <+ V(p, n);
    I(p, n) <+ 2.0 * I(sense);
  end
endmodule
"#,
            ),
            // A probe read back into a variable rather than into a residual.
            // The assignment passes stay postfix on this route, so what this
            // pins is that carrying the probe in the CFG at all no longer
            // refuses the module.
            (
                "current-probe-in-an-assignment",
                r#"
module cfg_closed_assigned_current_probe(p, n);
  inout p, n;
  electrical p, n, x;
  real sensed, reverse, port_n;
  analog begin
    I(x, n) <+ 2.0 * V(p, n);
    I(x, n) <+ 1.0;
    sensed = I(x, n);
    reverse = I(n, x);
    port_n = I(<n>);
  end
endmodule
"#,
            ),
            // A probe read *before* the contribution it names. There is no
            // slot to freeze it against — the shipped route registers a probe
            // only for a contribution it has already lowered, and answers this
            // one by splitting the assignment pass in two — so the CFG keeps
            // the running accumulator, which at that point is the entry block's
            // zero. That is the language's answer and a constant, so freezing
            // it would change nothing and refusing it would drop the module.
            (
                "current-probe-before-its-contribution",
                r#"
module cfg_closed_forward_current_probe(p, n);
  inout p, n;
  electrical p, n;
  real sensed;
  analog begin
    sensed = I(p, n);
    I(p, n) <+ V(p, n);
  end
endmodule
"#,
            ),
        ];
        for (case, source) in cases {
            let (model, artifact) = compile(source);
            let (plan, refused) = build_default_model_plan_reported(&model, &artifact)
                .unwrap_or_else(|error| panic!("{case}: the default plan builds: {error}"));
            assert!(
                refused.is_none(),
                "{case}: this construct is no longer a known divergence, so the CFG route must \
                 build it: {refused:?}"
            );
            for (field, form) in forms(&plan) {
                let expected = match field {
                    "stamp_values" | "jacobians" | "reactive_jacobians" => "block",
                    _ => "postfix",
                };
                assert_eq!(form, expected, "{case}: {field} entries are {expected}");
            }
        }
    }

    // A probe is a solver leaf; no entry reads a partially evaluated source.
    #[test]
    fn contribution_current_probes_use_solver_dependencies_in_both_plans() {
        let terminal_pair = r#"
module cfg_probe_terminal_pair(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ V(p, n);
    I(p, n) <+ I(p, n) * 0.1;
  end
endmodule
"#;
        let internal_node = r#"
module cfg_probe_internal_node(p, n);
  inout p, n;
  electrical p, n;
  electrical mid;
  analog begin
    I(p, mid) <+ V(p, mid);
    I(p) <+ I(p, mid) * V(p);
  end
endmodule
"#;

        for source in [terminal_pair, internal_node] {
            let (model, artifact) = compile(source);
            assert_eq!(model.internal_state_nodes.len(), 1);
            let (cfg, refused) = build_default_model_plan_reported(&model, &artifact).unwrap();
            assert!(refused.is_none(), "{refused:?}");
            let postfix = build_model_plan_with_canonical_ir(&model, &artifact).unwrap();
            for plan in [&cfg, &postfix] {
                assert!(
                    plan.current_dependencies
                        .stamp_values
                        .iter()
                        .all(Vec::is_empty)
                );
                assert!(
                    plan.current_dependencies
                        .stamp_value_prior_currents
                        .iter()
                        .all(Vec::is_empty)
                );
                assert!(
                    plan.current_dependencies
                        .jacobians
                        .iter()
                        .flatten()
                        .all(Vec::is_empty)
                );
                assert!(
                    plan.current_dependencies
                        .jacobian_prior_currents
                        .iter()
                        .flatten()
                        .all(Vec::is_empty)
                );
            }
        }
    }

    /// A body read of a prologue definition sees what the prologue wrote.
    ///
    /// The value half of the prologue class, evaluated on the *executable*
    /// lowering — the one [`build_model_plan_from_canonical_cfg`] builds — at a
    /// bias where the expected residual is a number a reader can check by hand.
    /// Each of these returned `0.0` before W-F4b, on a route that built the
    /// module and computed a wrong number rather than refusing it.
    ///
    /// The reference numbers are the flat route's, which is the language's:
    /// `cinit` is the fixture `array_vars::assignment_pattern_initializer_fills_elements`
    /// stamps at `4.0e-3`, and the scalar and localparam shapes are the two
    /// W-F4 measured at `9.0` and `6.0` against `Postfix`.
    ///
    /// The last case is the one a "run the prologue only where the body never
    /// assigns" fix would get wrong: `g` has a declaration initializer *and* a
    /// conditional body assignment, and on the arm that does not assign it the
    /// initializer's value must survive.
    #[test]
    fn the_prologue_reaches_a_body_read() {
        use crate::canonical_ir::{CfgEvalInputs, CfgModel, evaluate_cfg};
        use std::collections::{HashMap, HashSet};

        // (case, source, V(p, n), residual of `I(p, n)`)
        let cases: &[(&str, &str, f64, f64)] = &[
            (
                "declaration-initializer",
                r#"
module cinit(p, n);
  inout p, n;
  electrical p, n;
  real c[0:2] = '{0.5e-3, 1.5e-3, 2.0e-3};
  analog I(p, n) <+ (c[0] + c[1] + c[2]) * V(p, n);
endmodule
"#,
                1.0,
                4.0e-3,
            ),
            (
                "scalar-initializer",
                r#"
module cfg_prologue_scalar(p, n);
  inout p, n;
  electrical p, n;
  real g = 4.5;
  analog I(p, n) <+ g * V(p, n);
endmodule
"#,
                2.0,
                9.0,
            ),
            (
                "localparam",
                r#"
module cfg_prologue_localparam(p, n);
  inout p, n;
  electrical p, n;
  localparam real k = 3.0;
  real g;
  analog begin
    g = k;
    I(p, n) <+ g * V(p, n);
  end
endmodule
"#,
                2.0,
                6.0,
            ),
            (
                "initializer-a-body-arm-overwrites",
                r#"
module cfg_prologue_overwritten(p, n);
  inout p, n;
  electrical p, n;
  real g = 4.5;
  analog begin
    if (V(p, n) > 10.0)
      g = 1.0;
    I(p, n) <+ g * V(p, n);
  end
endmodule
"#,
                2.0,
                9.0,
            ),
        ];

        for (case, source, voltage, expected) in cases {
            let (_, artifact) = compile(source);
            let cfg = CfgModel::from_hir_for_executable_backend(&artifact.hir, &artifact.mir)
                .unwrap_or_else(|diagnostics| panic!("{case}: lowers: {diagnostics:?}"));
            let mut node_potentials = vec![0.0; artifact.mir.nodes.len()];
            node_potentials[0] = *voltage;
            let mut inputs = CfgEvalInputs {
                parameters: artifact
                    .mir
                    .parameters
                    .iter()
                    .map(|parameter| parameter.default.unwrap_or(0.0))
                    .collect(),
                parameter_given: vec![false; artifact.mir.parameters.len()],
                port_connected: vec![true; artifact.hir.ports.len()],
                event_state: vec![
                    0.0;
                    artifact
                        .hir
                        .variables
                        .iter()
                        .filter(|variable| variable.is_state)
                        .count()
                ],
                event_controls: HashMap::new(),
                node_potentials,
                branch_flows: vec![0.0; artifact.mir.branches.len()],
                branch_unknown_flows: vec![0.0; artifact.mir.branch_unknowns.len()],
                temperature: 300.15,
                thermal_voltage: 300.15 * rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
                thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
                multiplicity: 1.0,
                time: 0.0,
                analyses: HashSet::new(),
                simparams: Default::default(),
                ddt: 0.0,
                ddt_scale: 0.0,
                idt: 0.0,
                idt_scale: 0.0,
                integral_derivatives: Default::default(),
                staged: Vec::new(),
            };
            for phase in [
                rspice_veriloga_runtime::AnalogEvaluationPhase::Declarations,
                rspice_veriloga_runtime::AnalogEvaluationPhase::Initialization,
            ] {
                let initializer =
                    CfgModel::from_hir_for_initialization(&artifact.hir, &artifact.mir, phase)
                        .unwrap();
                let snapshot = evaluate_cfg(&initializer.function, &inputs).unwrap();
                inputs.event_state = initializer
                    .event_state_candidates
                    .iter()
                    .map(|id| snapshot.value(*id).unwrap())
                    .collect();
            }
            let snapshot = evaluate_cfg(&cfg.function, &inputs)
                .unwrap_or_else(|error| panic!("{case}: evaluates: {error:?}"));
            let residual = cfg
                .residuals
                .first()
                .and_then(|value| snapshot.value(*value))
                .unwrap_or_else(|| panic!("{case}: the residual is defined on every path"));
            assert_eq!(
                residual, *expected,
                "{case}: the executable CFG reads the prologue's value"
            );
        }
    }

    /// An event-controlled variable is read from its slot, not recomputed.
    ///
    /// The executable plan keeps the MIR route's assignment pass, which has
    /// already run `count = count + 1.0` into `count`'s runtime slot by the time
    /// a value entry executes. Applying the event body again on top of the leaf
    /// that reads that slot is what counted 2.0 against the shipped route's 1.0.
    ///
    /// Stated structurally, because that is the property rather than one
    /// arithmetic consequence of it: the residual's cone holds the
    /// `EventState` leaf — the same `LoadVariable` the postfix route reads —
    /// and holds nothing from the event body, so there is no second
    /// application left to get wrong. The generated lowering of the same module
    /// keeps the body, because there it *is* the computation.
    #[test]
    fn an_event_controlled_variable_is_read_from_its_slot() {
        use crate::canonical_ir::{CfgModel, CfgValueKind, prune_cfg_to_outputs};

        const SOURCE: &str = r#"
module cfg_event_frozen(p, n);
  inout p, n;
  electrical p, n;
  real count;
  analog begin
    @(initial_step("tran")) count = count + 1.0;
    I(p, n) <+ count;
  end
endmodule
"#;
        let (_, artifact) = compile(SOURCE);

        let residual_cone = |cfg: &CfgModel| {
            let (pruned, _) = prune_cfg_to_outputs(&cfg.function, &cfg.residuals);
            pruned
                .values
                .iter()
                .map(|value| value.kind.clone())
                .collect::<Vec<_>>()
        };

        let executable = CfgModel::from_hir_for_executable_backend(&artifact.hir, &artifact.mir)
            .expect("lowers");
        let cone = residual_cone(&executable);
        assert!(
            cone.iter()
                .any(|kind| matches!(kind, CfgValueKind::EventState(0))),
            "the residual reads the event-state leaf: {cone:?}"
        );
        assert!(
            !cone
                .iter()
                .any(|kind| matches!(kind, CfgValueKind::RealConstant(one) if *one == 1.0)),
            "the event body's increment is not applied a second time: {cone:?}"
        );

        let generated = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("lowers");
        let cone = residual_cone(&generated);
        assert!(
            cone.iter()
                .any(|kind| matches!(kind, CfgValueKind::RealConstant(one) if *one == 1.0)),
            "the generated lowering keeps the event body, which is its whole computation: \
             {cone:?}"
        );
    }

    #[test]
    fn a_pure_flow_probe_builds_a_zero_potential_constraint() {
        let source = r#"
module cfg_div_branch_flow(p, n);
  inout p, n;
  electrical p, n, s;
  branch (s) sense;
  analog I(p, n) <+ I(sense) * 2.0;
endmodule
"#;
        let (model, artifact) = compile(source);
        assert_eq!(model.internal_state_nodes.len(), 1);
        let (_, refused) = build_default_model_plan_reported(&model, &artifact)
            .expect("a pure flow probe is a zero-potential sensor");
        assert!(refused.is_none(), "{refused:?}");
    }
}
