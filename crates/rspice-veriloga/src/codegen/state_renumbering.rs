//! Renumber a compiled model's state slots from per-*emission* to per-*site*.
//!
//! Integration operators reuse a slot whenever bytecode emits the same arena
//! node, including primal reads inside derivative expressions. Separate
//! conversion passes can still create distinct arena nodes for one source
//! site, so canonical renumbering unifies those slots across the whole model.
//!
//! That was survivable while exactly one route evaluated each program. It stops
//! being survivable at the CFG flip, where the canonical route supplies
//! residuals, Jacobians and noise while assignments stay MIR-lowered: a `ddt`
//! or `$limit` in an assignment is then evaluated twice per solve. Under
//! per-site numbering the second evaluation writes the record the first one
//! wrote, which is idempotent; under per-emission numbering it writes a
//! *different* record, and the two integrate different histories.
//!
//! [`crate::canonical_ir::state`] records the per-site numbering — keyed by the
//! operator expression's `ExprId`, ranked within its family along the module's
//! executed roots. This pass rewrites every slot index in a [`CompiledModel`]
//! into that numbering, so both the VM and the JIT address one record per site.
//!
//! # How a slot is told which site owns it
//!
//! [`StateSlotMapping::build`] walks every program of the model and pairs each
//! with the canonical expression it was compiled from, using
//! [`pair_canonical_state_slots`]: within one family the *k*-th emission is the
//! *k*-th site. Which expression each pass pairs against:
//!
//! * **parameters** — the parameter's own default, bound or exclude
//!   expression.
//! * **assignments** and the **noise-assignment pass** (empty, and so nothing
//!   to pair, whenever the replay mirrors the ordinary pass) — the module's
//!   whole statement pass at once, against
//!   [`CanonicalStateLayout::statement_prefix`]. Pass level rather than step
//!   level because the step-to-statement correspondence is a reconstruction
//!   from target variable indices, and the question the renumbering actually
//!   asks is whether the *k*-th emission of a family in the pass is the *k*-th
//!   statement site of that family.
//! * **equation value programs** — the equation's expression. Derivative
//!   programs reuse ownership established by the value program when their
//!   repeated or pruned primal reads already name slots of that expression.
//! * **noise PSD and exponent programs** — the executed operands of the
//!   matching structural noise process. Body copies resolve through the HIR
//!   correspondence before their state sites are paired.
//! * **reactive derivative programs**, **noise injection gain programs** and the
//!   **`zi` definition operand programs** — no canonical root. A reactive
//!   Jacobian is lowered from a MIR rebuilt around the extracted charge, so
//!   there is no expression to pair it against. Those programs are still
//!   *rewritten*: their slots have to have been claimed by some rooted program
//!   of the same module, and a slot no rooted program claims is a refusal
//!   ([`StateRenumberingError::SlotUnclaimed`]) rather than a slot left at its
//!   emitted number.
//!
//! # Compile-time arrays
//!
//! Four families read compile-time data by slot: `laplace` reads
//! [`CompiledModel::laplace_filters`], `zi` reads
//! [`CompiledModel::zi_filters`] and its definitions, and `$table_model` reads
//! [`CompiledModel::lookup_tables`]. The `transition` corner policy comes from
//! [`CompiledModel::transition_tolerances`]. Renumbering an instruction of one of those
//! families without moving the datum it names would point it at the wrong
//! filter, so the pass permutes those arrays alongside the instructions. In
//! practice the generator allocates those families through a site map or by
//! content, so the two numberings already agree and the permutation is the
//! identity; the code is here because "already agrees" is a property of the
//! shipped corpus, not a guarantee about a user's module.
//!
//! # Refusal
//!
//! Every failure is named. The state-slot pairing census
//! (`crate::native::state_pairing_census`) measures this same mapping over all
//! forty-three shipped modules and finds it total, functional and complete —
//! but a user module is not the shipped corpus, and a module whose slots cannot
//! be told which site owns them must refuse to compile rather than be silently
//! misnumbered.

use std::collections::{HashMap, HashSet};

use crate::canonical_ir::{
    CanonicalStateFamily, CanonicalStateLayout, CanonicalStateOperator, ExprId, HirExprKind,
    HirModel, MirModel,
};
use crate::codegen::state_slots::{
    CanonicalStateSiteScan, carries_state, pair_canonical_state_slots,
};
use crate::codegen::{
    AssignmentStep, BytecodeProgram, CompiledModel, CompiledZiPolynomial, Instruction,
};
use crate::metrics::{PipelineCancelled, PipelineControl, code_generation_checkpoint};

/// Why a compiled model could not be given the canonical per-site state
/// numbering.
///
/// Each variant names the module, so a refusal points at the source that has to
/// change rather than at the compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateRenumberingError {
    /// A program and the canonical expression it was compiled from disagree
    /// about how many records of a family they hold, so no correlation exists.
    PairingIncomplete { module: String, detail: String },
    /// Two canonical sites claim one emitted slot, which would make the
    /// rewrite a non-function.
    SlotClaimedTwice { module: String, detail: String },
    /// A paired site is not numbered by the module's executed layout, so there
    /// is no site slot to rewrite into.
    SiteNotNumbered { module: String, detail: String },
    /// A slot some instruction addresses is claimed by no canonical site,
    /// which would leave that instruction reading a record nothing writes.
    SlotUnclaimed {
        module: String,
        family: CanonicalStateFamily,
        slot: usize,
    },
    /// A family backed by a compile-time array moves, but its new numbering is
    /// not a permutation of the array's indices, so the data cannot follow the
    /// instructions.
    BackedArrayNotPermutable {
        module: String,
        family: CanonicalStateFamily,
        detail: String,
    },
    /// The compile was stopped before the numbering was done.
    Cancelled(PipelineCancelled),
}

impl std::fmt::Display for StateRenumberingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled(cancelled) => write!(f, "{cancelled}"),
            Self::PairingIncomplete { module, detail } => write!(
                f,
                "module `{module}` state slots cannot be correlated with their canonical sites: \
                 {detail}"
            ),
            Self::SlotClaimedTwice { module, detail } => write!(
                f,
                "module `{module}` has an emitted state slot claimed by two canonical sites: \
                 {detail}"
            ),
            Self::SiteNotNumbered { module, detail } => write!(
                f,
                "module `{module}` owns a state site the executed layout does not number: {detail}"
            ),
            Self::SlotUnclaimed {
                module,
                family,
                slot,
            } => write!(
                f,
                "module `{module}` addresses {family:?} state slot {slot}, which no canonical site \
                 claims"
            ),
            Self::BackedArrayNotPermutable {
                module,
                family,
                detail,
            } => write!(
                f,
                "module `{module}` renumbers its {family:?} records, but the compiled data they \
                 name cannot follow: {detail}"
            ),
        }
    }
}

impl std::error::Error for StateRenumberingError {}

/// Which of the generator's passes a program belongs to.
///
/// Named rather than described because a refusal is only actionable if it says
/// which pass compiled the program that could not be paired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pass {
    Parameter,
    Assignment,
    NoiseAssignment,
    EquationPrimal,
    EquationDerivative,
    ReactiveDerivative,
    NoiseSource,
    ZiDefinition,
}

impl Pass {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Parameter => "parameter",
            Self::Assignment => "assignment",
            Self::NoiseAssignment => "noise-assignment",
            Self::EquationPrimal => "equation-primal",
            Self::EquationDerivative => "equation-derivative",
            Self::ReactiveDerivative => "reactive-derivative",
            Self::NoiseSource => "noise-source",
            Self::ZiDefinition => "zi-definition",
        }
    }
}

/// The renumbering one module would get, and everything that could stop it.
///
/// Built once and read two ways: [`renumber_state_slots_to_canonical_sites`]
/// refuses on any defect and then applies the map, while the state-slot pairing
/// census reports the same fields as columns over the shipped corpus. Sharing
/// the construction is deliberate — the census verifies the code the compiler
/// runs, not a second implementation of it.
#[derive(Default)]
pub(crate) struct StateSlotMapping {
    /// Noise operands are evaluated by metadata programs, not ordinary
    /// assignment or equation programs that substitute the noise primal zero.
    noise_metadata_sites: HashSet<ExprId>,
    /// Bytecode programs walked, in every pass.
    pub(crate) programs: usize,
    /// Of those, the ones carrying at least one state instruction.
    pub(crate) state_programs: usize,
    /// Of those, the ones every operator family paired for.
    pub(crate) paired_units: usize,
    /// State-carrying programs in a pass with no canonical root to pair
    /// against.
    pub(crate) unrooted_state_programs: usize,
    /// The renumbering: an emitted slot and the canonical site that claims it,
    /// with that site's number in the executed layout.
    pub(crate) map: HashMap<(CanonicalStateFamily, usize), (ExprId, u32)>,
    /// Every `(family, slot)` any program of the module addresses.
    pub(crate) allocated: HashSet<(CanonicalStateFamily, usize)>,
    /// Rooted programs whose slot counts do not match their canonical
    /// expression.
    pub(crate) mismatches: Vec<String>,
    /// Emitted slots claimed by two different canonical sites.
    pub(crate) conflicts: Vec<String>,
    /// Paired sites the executed layout does not number.
    pub(crate) unnumbered: Vec<String>,
    /// State-carrying programs in a pass with no canonical root, listed
    /// separately from [`Self::mismatches`]: those slots are still rewritable
    /// as long as a rooted program of the same module claimed them, which is
    /// what the unreached tally decides.
    pub(crate) unrooted: Vec<String>,
}

impl StateSlotMapping {
    /// Walk every program of one compiled module, pairing what has a root.
    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    pub(crate) fn build(model: &CompiledModel, hir: &HirModel, mir: &MirModel) -> Self {
        match Self::build_with_control(model, hir, mir, &crate::metrics::NoPipelineControl) {
            Ok(mapping) => mapping,
            Err(error) => unreachable!("the no-op pipeline control cannot cancel: {error}"),
        }
    }

    fn build_with_control(
        model: &CompiledModel,
        hir: &HirModel,
        mir: &MirModel,
        control: &dyn PipelineControl,
    ) -> Result<Self, PipelineCancelled> {
        let layout = CanonicalStateLayout::from_hir(hir);
        let statements = CanonicalStateLayout::statement_prefix(hir);
        let mut mapping = Self::default();
        let mut scans: HashMap<ExprId, CanonicalStateSiteScan> = HashMap::new();

        mapping.walk_parameters(model, mir, &layout, &mut scans);
        mapping.walk_equation_tolerances(model, mir, &layout, &mut scans);
        mapping.walk_noise_sources(model, hir, mir, &layout, &mut scans);
        mapping.pair_assignment_pass(
            &layout,
            &statements,
            Pass::Assignment,
            &model.assignment_steps,
            control,
        )?;
        mapping.pair_assignment_pass(
            &layout,
            &statements,
            Pass::NoiseAssignment,
            &model.noise_assignment_steps,
            control,
        )?;
        mapping.walk_stamps(model, mir, &layout, &mut scans);
        mapping.walk_unrooted(model);

        Ok(mapping)
    }

    /// Every `(family, slot)` addressed by some program that no canonical site
    /// claims.
    ///
    /// The denominator of the rewrite: an instruction whose slot is not here
    /// has a site to be renumbered into, and one that is here does not.
    pub(crate) fn unreached(&self) -> Vec<(CanonicalStateFamily, usize)> {
        let mut unreached = self
            .allocated
            .iter()
            .filter(|key| !self.map.contains_key(*key))
            .copied()
            .collect::<Vec<_>>();
        unreached.sort_by_key(|(family, slot)| (format!("{family:?}"), *slot));
        unreached
    }

    /// Slots whose canonical site number is not the number they were emitted
    /// with — what adopting the per-site numbering actually moves.
    pub(crate) fn moved(&self) -> usize {
        self.map
            .iter()
            .filter(|((_, emitted), (_, site))| *emitted != *site as usize)
            .count()
    }

    /// The first defect that makes the module unrenumberable, if any.
    fn refusal(&self, module: &str) -> Option<StateRenumberingError> {
        if let Some(detail) = self.mismatches.first() {
            return Some(StateRenumberingError::PairingIncomplete {
                module: module.to_owned(),
                detail: detail.clone(),
            });
        }
        if let Some(detail) = self.conflicts.first() {
            return Some(StateRenumberingError::SlotClaimedTwice {
                module: module.to_owned(),
                detail: detail.clone(),
            });
        }
        if let Some(detail) = self.unnumbered.first() {
            return Some(StateRenumberingError::SiteNotNumbered {
                module: module.to_owned(),
                detail: detail.clone(),
            });
        }
        if let Some((family, slot)) = self.unreached().first().copied() {
            return Some(StateRenumberingError::SlotUnclaimed {
                module: module.to_owned(),
                family,
                slot,
            });
        }
        None
    }

    /// The site number an emitted slot is rewritten into.
    fn target(&self, family: CanonicalStateFamily, emitted: usize) -> Option<usize> {
        self.map
            .get(&(family, emitted))
            .map(|(_, slot)| *slot as usize)
    }

    /// Record every slot the program addresses, whether or not it is paired.
    fn note_allocated(&mut self, program: &BytecodeProgram) {
        for instruction in &program.instructions {
            for operator in CanonicalStateOperator::ALL {
                if let Some(slot) = operator.bytecode_slot(instruction) {
                    self.allocated.insert((operator.family(), slot));
                }
            }
        }
    }

    /// Attach one emitted slot to the canonical site that owns it.
    fn claim(
        &mut self,
        layout: &CanonicalStateLayout,
        family: CanonicalStateFamily,
        emitted: usize,
        site: ExprId,
        where_: &str,
    ) {
        let Some(numbered) = layout.site(site) else {
            self.unnumbered.push(format!(
                "{where_}: canonical site {site} owns emitted {family:?} slot {emitted} but the \
                 executed layout numbers no record for it"
            ));
            return;
        };
        match self.map.entry((family, emitted)) {
            std::collections::hash_map::Entry::Occupied(held) => {
                let (first, _) = *held.get();
                if first != site {
                    self.conflicts.push(format!(
                        "{where_}: emitted {family:?} slot {emitted} is claimed by canonical sites \
                         {first} and {site}"
                    ));
                }
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert((site, numbered.slot));
            }
        }
    }

    /// Pair one program against the canonical expression it was compiled from.
    fn pair_rooted_program(
        &mut self,
        mir: &MirModel,
        layout: &CanonicalStateLayout,
        scans: &mut HashMap<ExprId, CanonicalStateSiteScan>,
        pass: Pass,
        label: &str,
        root: ExprId,
        program: &BytecodeProgram,
    ) {
        self.programs += 1;
        self.note_allocated(program);
        if !carries_state(program) {
            return;
        }
        self.state_programs += 1;

        // Memoized per root: an equation's scan is walked once and reused by
        // its value program and each of its derivative programs, which on a
        // compact model is the difference between one traversal of a large tree
        // and one per Jacobian entry.
        let scan = match scans.entry(root) {
            std::collections::hash_map::Entry::Occupied(held) => held.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                match CanonicalStateSiteScan::for_expression(mir, root) {
                    Ok(scan) => slot.insert(scan),
                    Err(missing) => {
                        self.mismatches.push(format!(
                            "{} {label}: canonical scan of expression {root} failed: {missing}",
                            pass.name()
                        ));
                        return;
                    }
                }
            }
        };

        let ordinary_scan = (matches!(pass, Pass::EquationPrimal | Pass::EquationDerivative)
            && !self.noise_metadata_sites.is_empty())
        .then(|| scan.without_sites(&self.noise_metadata_sites));
        let scan = ordinary_scan.as_ref().unwrap_or(scan);
        let mut paired = true;
        for operator in CanonicalStateOperator::ALL {
            // Differentiation may reorder, repeat or remove primal reads.
            // Reuse their established ownership instead of pairing those
            // reads positionally with the original expression's whole tree.
            if pass == Pass::EquationDerivative
                && program
                    .instructions
                    .iter()
                    .filter_map(|instruction| operator.bytecode_slot(instruction))
                    .all(|slot| {
                        self.map
                            .get(&(operator.family(), slot))
                            .is_some_and(|(site, _)| scan.sites(operator).contains(site))
                    })
            {
                continue;
            }
            match pair_canonical_state_slots(root, scan, program, operator) {
                Ok(pairs) => {
                    for (site, emitted) in pairs {
                        self.claim(
                            layout,
                            operator.family(),
                            emitted,
                            site,
                            &format!("{} {label}", pass.name()),
                        );
                    }
                }
                Err(error) => {
                    paired = false;
                    self.mismatches
                        .push(format!("{} {label}: {error}", pass.name()));
                }
            }
        }
        if paired {
            self.paired_units += 1;
        }
    }

    /// Note a program in a pass with no canonical root.
    fn note_unrooted_program(&mut self, pass: Pass, label: &str, program: &BytecodeProgram) {
        self.programs += 1;
        self.note_allocated(program);
        if carries_state(program) {
            self.state_programs += 1;
            self.unrooted_state_programs += 1;
            let families = CanonicalStateOperator::ALL
                .iter()
                .filter(|operator| {
                    program
                        .instructions
                        .iter()
                        .any(|instruction| operator.bytecode_slot(instruction).is_some())
                })
                .map(|operator| operator.name())
                .collect::<Vec<_>>();
            self.unrooted.push(format!(
                "{} {label}: carries {families:?} state with no canonical root to pair against",
                pass.name()
            ));
        }
    }

    fn walk_parameters(
        &mut self,
        model: &CompiledModel,
        mir: &MirModel,
        layout: &CanonicalStateLayout,
        scans: &mut HashMap<ExprId, CanonicalStateSiteScan>,
    ) {
        for (index, parameter) in model.parameters.iter().enumerate() {
            let canonical = mir.parameters.get(index);
            let range = canonical.and_then(|parameter| parameter.range.as_ref());
            // Named slots rather than two collected lists. A parameter with a
            // constant default and an expression-valued bound compiles a `min`
            // program and no `default` program, so a positional zip over the
            // *present* programs would hand the bound program the default's
            // expression - a pairing that could refuse a module for a mistake
            // made here rather than by the generator.
            let mut slots: Vec<(String, &BytecodeProgram, Option<ExprId>)> = Vec::new();
            if let Some(program) = parameter.default_program.as_ref() {
                slots.push((
                    format!("parameter[{index}].default"),
                    program,
                    canonical
                        .and_then(|parameter| parameter.default_expr.as_ref().map(|expr| expr.id)),
                ));
            }
            if let Some(program) = parameter.min_program.as_ref() {
                slots.push((
                    format!("parameter[{index}].min"),
                    program,
                    range.and_then(|range| range.min_expression.as_ref().map(|expr| expr.id)),
                ));
            }
            if let Some(program) = parameter.max_program.as_ref() {
                slots.push((
                    format!("parameter[{index}].max"),
                    program,
                    range.and_then(|range| range.max_expression.as_ref().map(|expr| expr.id)),
                ));
            }
            for (position, program) in parameter.exclude_programs.iter().enumerate() {
                slots.push((
                    format!("parameter[{index}].exclude[{position}]"),
                    program,
                    range
                        .and_then(|range| range.exclude_expressions.get(position))
                        .map(|expr| expr.id),
                ));
            }
            let mut endpoints = range
                .into_iter()
                .flat_map(|r| &r.intervals)
                .flat_map(|i| i.expressions());
            for (position, program) in parameter
                .intervals
                .iter()
                .flat_map(|i| i.expressions())
                .enumerate()
            {
                slots.push((
                    format!("parameter[{index}].endpoint[{position}]"),
                    program,
                    endpoints.next().map(|expr| expr.id),
                ));
            }
            for (label, program, root) in slots {
                match root {
                    Some(root) => self.pair_rooted_program(
                        mir,
                        layout,
                        scans,
                        Pass::Parameter,
                        &label,
                        root,
                        program,
                    ),
                    None => self.note_unrooted_program(Pass::Parameter, &label, program),
                }
            }
        }
    }

    fn walk_equation_tolerances(
        &mut self,
        model: &CompiledModel,
        mir: &MirModel,
        layout: &CanonicalStateLayout,
        scans: &mut HashMap<ExprId, CanonicalStateSiteScan>,
    ) {
        for (index, source) in model.branch_sources.iter().enumerate() {
            if let Some(program) = &source.equation_abstol {
                let root = mir
                    .branch_unknowns
                    .get(index)
                    .and_then(|branch| mir.equations.get(usize::from(branch.equation)))
                    .and_then(|equation| equation.equation_abstol.as_ref());
                let label = format!("branch[{index}].abstol");
                match root {
                    Some(root) => self.pair_rooted_program(
                        mir,
                        layout,
                        scans,
                        Pass::Parameter,
                        &label,
                        root.id,
                        program,
                    ),
                    None => self.note_unrooted_program(Pass::Parameter, &label, program),
                }
            }
        }
    }

    fn walk_stamps(
        &mut self,
        model: &CompiledModel,
        mir: &MirModel,
        layout: &CanonicalStateLayout,
        scans: &mut HashMap<ExprId, CanonicalStateSiteScan>,
    ) {
        for (index, stamp) in model.stamp_programs.iter().enumerate() {
            let root = mir
                .equations
                .get(index)
                .map(|equation| equation.expression.id);
            let Some(root) = root else {
                self.note_unrooted_program(
                    Pass::EquationPrimal,
                    &format!("stamp[{index}].value"),
                    &stamp.value_program,
                );
                continue;
            };
            self.pair_rooted_program(
                mir,
                layout,
                scans,
                Pass::EquationPrimal,
                &format!("stamp[{index}].value"),
                root,
                &stamp.value_program,
            );
            if let Some(condition) = &stamp.static_condition {
                self.pair_rooted_program(
                    mir,
                    layout,
                    scans,
                    Pass::EquationPrimal,
                    &format!("stamp[{index}].static_condition"),
                    root,
                    condition,
                );
            }
            // One `compile_expr` per *pair* of entries on a current
            // contribution, one per entry on a branch row: the positive and
            // negative KCL rows share one compiled derivative by `clone()`, so
            // walking both would pair the same program twice.
            let stride = if stamp.branch_ordinal.is_none() { 2 } else { 1 };
            if let Some(program) = &stamp.limiter_correction {
                self.pair_rooted_program(
                    mir,
                    layout,
                    scans,
                    Pass::EquationDerivative,
                    &format!("stamp[{index}].limiter_correction"),
                    root,
                    program,
                );
            }
            for (position, entry) in stamp.jacobian_programs.iter().step_by(stride).enumerate() {
                self.pair_rooted_program(
                    mir,
                    layout,
                    scans,
                    Pass::EquationDerivative,
                    &format!("stamp[{index}].jacobian[{position}]"),
                    root,
                    &entry.program,
                );
            }
        }
    }

    /// Pair raw noise metadata with its syntactic process, independently of
    /// which circuit equations receive that process's injections.
    fn walk_noise_sources(
        &mut self,
        model: &CompiledModel,
        hir: &HirModel,
        mir: &MirModel,
        layout: &CanonicalStateLayout,
        scans: &mut HashMap<ExprId, CanonicalStateSiteScan>,
    ) {
        let mut roots = HashMap::new();
        if !model.noise_sources.is_empty() {
            for expression in &hir.expressions {
                let HirExprKind::NoiseSource {
                    process_id,
                    source,
                    operands,
                    ..
                } = &expression.kind
                else {
                    continue;
                };
                if !matches!(source.as_str(), "White" | "Flicker") {
                    continue;
                }
                let Some(&power) = operands.first() else {
                    continue;
                };
                let executed = |id| hir.executed_correspondence.executed(id).unwrap_or(id);
                let pair = (executed(power), operands.get(1).copied().map(executed));
                if let Some(previous) = roots.insert(*process_id as usize, pair)
                    && previous != pair
                {
                    self.mismatches.push(format!(
                        "noise process {process_id} has conflicting canonical metadata roots"
                    ));
                }
            }
        }
        for (index, source) in model.noise_sources.iter().enumerate() {
            let root = roots.get(&source.process_id);
            let programs =
                std::iter::once(("psd", &source.psd_program, root.map(|&(power, _)| power))).chain(
                    source.exponent_program.as_ref().map(|program| {
                        (
                            "exponent",
                            program,
                            root.and_then(|&(_, exponent)| exponent),
                        )
                    }),
                );
            for (field, program, root) in programs {
                let label = format!("noise[{index}].{field}");
                if let Some(root) = root {
                    if let std::collections::hash_map::Entry::Vacant(entry) = scans.entry(root)
                        && let Ok(scan) = CanonicalStateSiteScan::for_expression(mir, root)
                    {
                        entry.insert(scan);
                    }
                    if let Some(scan) = scans.get(&root) {
                        for operator in CanonicalStateOperator::ALL {
                            self.noise_metadata_sites.extend(scan.sites(operator));
                        }
                    }
                    self.pair_rooted_program(
                        mir,
                        layout,
                        scans,
                        Pass::NoiseSource,
                        &label,
                        root,
                        program,
                    );
                } else {
                    self.note_unrooted_program(Pass::NoiseSource, &label, program);
                }
            }
        }
    }

    /// The passes with no canonical root: reactive derivatives, noise routing
    /// gains and `zi` definition operands.
    ///
    /// Walked so their slots enter [`Self::allocated`]. They contribute nothing
    /// to the map, so a slot only they address is unreached and refuses the
    /// module.
    fn walk_unrooted(&mut self, model: &CompiledModel) {
        for (index, stamp) in model.stamp_programs.iter().enumerate() {
            let stride = if stamp.branch_ordinal.is_none() { 2 } else { 1 };
            for (position, entry) in stamp.reactive_jacobians.iter().step_by(stride).enumerate() {
                self.note_unrooted_program(
                    Pass::ReactiveDerivative,
                    &format!("stamp[{index}].reactive_jacobian[{position}]"),
                    &entry.program,
                );
            }
        }

        for (index, source) in model.noise_sources.iter().enumerate() {
            for (position, injection) in source.injections.iter().enumerate() {
                self.note_unrooted_program(
                    Pass::NoiseSource,
                    &format!("noise[{index}].injection[{position}].gain"),
                    &injection.gain_program,
                );
            }
        }

        for (index, definition) in model.zi_filter_definitions.iter().enumerate() {
            let mut note = |suffix: String, program: &BytecodeProgram| {
                self.note_unrooted_program(
                    Pass::ZiDefinition,
                    &format!("zi_definition[{index}].{suffix}"),
                    program,
                );
            };
            for (half, polynomial) in [
                ("numerator", &definition.numerator),
                ("denominator", &definition.denominator),
            ] {
                match polynomial {
                    CompiledZiPolynomial::Coefficients(programs) => {
                        for (position, program) in programs.iter().enumerate() {
                            note(format!("{half}.coefficient[{position}]"), program);
                        }
                    }
                    CompiledZiPolynomial::Roots(pairs) => {
                        for (position, (real, imaginary)) in pairs.iter().enumerate() {
                            note(format!("{half}.root[{position}].real"), real);
                            note(format!("{half}.root[{position}].imaginary"), imaginary);
                        }
                    }
                }
            }
            note("period".to_owned(), &definition.period);
            note("first_transition".to_owned(), &definition.first_transition);
        }
    }

    /// Pair a whole assignment pass against the module's statement sites.
    ///
    /// An empty pass pairs nothing and claims nothing, which is exactly right
    /// for the noise pass of a module whose replay is the ordinary pass: the
    /// records that replay addresses are the ordinary pass's own, and the
    /// ordinary pass has already claimed them.
    ///
    /// Spelled against [`CanonicalStateLayout::statement_prefix`] rather than
    /// against a scan because the layout is the numbering the rewrite writes
    /// *into*, so a pass that pairs here pairs against the thing that will
    /// consume it.
    ///
    /// # Which emissions count
    ///
    /// Each site is paired with its distinct slot in first-appearance order.
    /// Value programs and derivative shadows can address that slot repeatedly.
    /// Families allocated by a counter have unique slots already, so the same
    /// deduplication also preserves their original order and count.
    fn pair_assignment_pass(
        &mut self,
        layout: &CanonicalStateLayout,
        statements: &CanonicalStateLayout,
        pass: Pass,
        steps: &[AssignmentStep],
        control: &dyn PipelineControl,
    ) -> Result<(), PipelineCancelled> {
        self.note_assignment_pass_programs(steps, control)?;
        let mut emitted = Vec::new();
        assignment_pass_state(steps, &mut emitted, control)?;
        if emitted.is_empty() {
            return Ok(());
        }
        let mut paired = true;
        for operator in CanonicalStateOperator::ALL {
            let sites = statements
                .sites()
                .iter()
                .filter(|site| {
                    site.kind == operator && !self.noise_metadata_sites.contains(&site.operator)
                })
                .map(|site| site.operator)
                .collect::<Vec<_>>();
            let mut slots = emitted
                .iter()
                .filter_map(|instruction| operator.bytecode_slot(instruction))
                .collect::<Vec<_>>();
            let mut seen = HashSet::new();
            slots.retain(|slot| seen.insert(*slot));
            if sites.len() != slots.len() {
                paired = false;
                self.mismatches.push(format!(
                    "{} pass: statements own {} {} sites {sites:?} but the pass emits {} slots \
                     {slots:?}",
                    pass.name(),
                    sites.len(),
                    operator.name(),
                    slots.len(),
                ));
                continue;
            }
            for (site, slot) in sites.into_iter().zip(slots) {
                self.claim(
                    layout,
                    operator.family(),
                    slot,
                    site,
                    &format!("{} pass", pass.name()),
                );
            }
        }
        if paired {
            self.paired_units += 1;
        }
        Ok(())
    }

    /// Count the programs of an assignment pass and record every slot they
    /// address.
    fn note_assignment_pass_programs(
        &mut self,
        steps: &[AssignmentStep],
        control: &dyn PipelineControl,
    ) -> Result<(), PipelineCancelled> {
        for step in steps {
            code_generation_checkpoint(control)?;
            match step {
                AssignmentStep::Initialization { body, .. } => {
                    self.note_assignment_pass_programs(body, control)?
                }
                AssignmentStep::Task(task) => {
                    for program in task.expressions() {
                        self.programs += 1;
                        self.note_allocated(program);
                        self.state_programs += usize::from(carries_state(program));
                    }
                }
                AssignmentStep::Assign(assignment) => {
                    self.programs += 1;
                    self.note_allocated(&assignment.program);
                    self.state_programs += usize::from(carries_state(&assignment.program));
                }
                AssignmentStep::AssignIndexed { index, value, .. } => {
                    for program in [value, index] {
                        self.programs += 1;
                        self.note_allocated(program);
                        self.state_programs += usize::from(carries_state(program));
                    }
                }
                AssignmentStep::Loop { condition, body } => {
                    self.programs += 1;
                    self.note_allocated(condition);
                    self.state_programs += usize::from(carries_state(condition));
                    self.note_assignment_pass_programs(body, control)?;
                }
            }
        }
        Ok(())
    }
}

/// Every state instruction of an assignment pass, in the order the generator
/// emitted them.
///
/// Including the ordering detail that decides the answer:
/// `compile_assignment_items` binds an indexed assignment's *value* program
/// before it compiles the index expression.
fn assignment_pass_state(
    steps: &[AssignmentStep],
    out: &mut Vec<Instruction>,
    control: &dyn PipelineControl,
) -> Result<(), PipelineCancelled> {
    for step in steps {
        code_generation_checkpoint(control)?;
        match step {
            AssignmentStep::Initialization { body, .. } => {
                assignment_pass_state(body, out, control)?
            }
            AssignmentStep::Task(task) => task
                .expressions()
                .for_each(|program| push_state(program, out)),
            AssignmentStep::Assign(assignment) => push_state(&assignment.program, out),
            AssignmentStep::AssignIndexed { index, value, .. } => {
                push_state(value, out);
                push_state(index, out);
            }
            AssignmentStep::Loop { condition, body } => {
                push_state(condition, out);
                assignment_pass_state(body, out, control)?;
            }
        }
    }
    Ok(())
}

fn push_state(program: &BytecodeProgram, out: &mut Vec<Instruction>) {
    out.extend(
        program
            .instructions
            .iter()
            .filter(|instruction| {
                CanonicalStateOperator::ALL
                    .iter()
                    .any(|operator| operator.bytecode_slot(instruction).is_some())
            })
            .cloned(),
    );
}

/// Rewrite every state slot of a compiled model into its canonical site's
/// number.
///
/// Returns how many `(family, slot)` pairs moved; zero means the generator's
/// numbering already was the per-site one, which is the case for thirty-one of
/// the forty-three shipped modules.
///
/// The pass is idempotent: running it on a model it has already renumbered
/// maps each site's slot to itself.
#[cfg(test)]
pub(crate) fn renumber_state_slots_to_canonical_sites(
    model: &mut CompiledModel,
    hir: &HirModel,
    mir: &MirModel,
) -> Result<usize, StateRenumberingError> {
    renumber_state_slots_with_control(model, hir, mir, &crate::metrics::NoPipelineControl)
}

pub(crate) fn renumber_state_slots_with_control(
    model: &mut CompiledModel,
    hir: &HirModel,
    mir: &MirModel,
    control: &dyn PipelineControl,
) -> Result<usize, StateRenumberingError> {
    let mapping = StateSlotMapping::build_with_control(model, hir, mir, control)
        .map_err(StateRenumberingError::Cancelled)?;
    let module = model.name.to_string();
    if let Some(refusal) = mapping.refusal(&module) {
        return Err(refusal);
    }
    let moved = mapping.moved();
    if moved == 0 {
        return Ok(0);
    }

    permute_backed_arrays(model, &mapping, &module)?;

    // The walk visits every program of the model. Once told to stop it only
    // passes over what is left; the half-renumbered model is dropped below.
    let mut cancelled = None;
    let mut rewrite = |program: &mut BytecodeProgram| {
        if cancelled.is_some() {
            return;
        }
        if let Err(stop) = code_generation_checkpoint(control) {
            cancelled = Some(stop);
            return;
        }
        for instruction in &mut program.instructions {
            for operator in CanonicalStateOperator::ALL {
                let Some(emitted) = operator.bytecode_slot(instruction) else {
                    continue;
                };
                // `refusal` established that every addressed slot is mapped,
                // so the lookup cannot miss; leaving the slot alone if it
                // somehow did would be the one outcome worth avoiding, and the
                // debug assertion says so without costing a release branch.
                if let Some(site) = mapping.target(operator.family(), emitted) {
                    operator.rewrite_bytecode_slot(instruction, site);
                } else {
                    debug_assert!(
                        false,
                        "unmapped {:?} slot {emitted} survived the refusal check",
                        operator.family()
                    );
                }
                break;
            }
        }
    };
    for_each_program_mut(model, &mut rewrite);
    if let Some(stop) = cancelled {
        return Err(StateRenumberingError::Cancelled(stop));
    }

    Ok(moved)
}

/// Move the compile-time data a renumbered family names so it stays under its
/// instruction.
fn permute_backed_arrays(
    model: &mut CompiledModel,
    mapping: &StateSlotMapping,
    module: &str,
) -> Result<(), StateRenumberingError> {
    permute(
        CanonicalStateFamily::LookupTable,
        mapping,
        module,
        &mut model.lookup_tables,
    )?;
    permute(
        CanonicalStateFamily::TransitionFilter,
        mapping,
        module,
        &mut model.transition_tolerances,
    )?;
    permute(
        CanonicalStateFamily::LaplaceFilter,
        mapping,
        module,
        &mut model.laplace_filters,
    )?;
    // The two `zi` arrays are index-aligned: the definition at slot `n`
    // freezes into the filter at slot `n`, so they permute together or the
    // lazy freeze writes the wrong site's coefficients.
    permute(
        CanonicalStateFamily::ZiFilter,
        mapping,
        module,
        &mut model.zi_filters,
    )?;
    permute(
        CanonicalStateFamily::ZiFilter,
        mapping,
        module,
        &mut model.zi_filter_definitions,
    )
}

/// Reorder one compile-time array so entry `i` moves to the site slot that
/// claims emitted slot `i`.
fn permute<T>(
    family: CanonicalStateFamily,
    mapping: &StateSlotMapping,
    module: &str,
    items: &mut Vec<T>,
) -> Result<(), StateRenumberingError> {
    let targets = (0..items.len())
        .map(|emitted| mapping.target(family, emitted).unwrap_or(emitted))
        .collect::<Vec<_>>();
    if targets.iter().copied().eq(0..items.len()) {
        return Ok(());
    }
    let mut seen = vec![false; items.len()];
    for &target in &targets {
        let Some(slot) = seen.get_mut(target) else {
            return Err(StateRenumberingError::BackedArrayNotPermutable {
                module: module.to_owned(),
                family,
                detail: format!(
                    "canonical slot {target} is outside the {} compiled entries",
                    items.len()
                ),
            });
        };
        if std::mem::replace(slot, true) {
            return Err(StateRenumberingError::BackedArrayNotPermutable {
                module: module.to_owned(),
                family,
                detail: format!("two compiled entries renumber to canonical slot {target}"),
            });
        }
    }

    let mut placed: Vec<Option<T>> = (0..items.len()).map(|_| None).collect();
    for (emitted, item) in items.drain(..).enumerate() {
        placed[targets[emitted]] = Some(item);
    }
    items.extend(placed.into_iter().map(|item| {
        item.expect("every canonical slot was claimed exactly once by the permutation check")
    }));
    Ok(())
}

/// Every bytecode program a compiled model holds.
///
/// Exhaustively destructured on purpose: a new program-bearing field on
/// [`CompiledModel`] stops the build here rather than shipping a program whose
/// state slots keep the emitted numbering while the rest of the module moves to
/// the per-site one.
pub(crate) fn for_each_program_mut(
    model: &mut CompiledModel,
    visit: &mut impl FnMut(&mut BytecodeProgram),
) {
    let CompiledModel {
        name: _,
        source_digest: _,
        limexp: _,
        requires_nodeset_phase: _,
        has_ddx: _,
        has_dynamic_ddx: _,
        num_terminals: _,
        terminal_names: _,
        parameters,
        num_variables: _,
        variable_names: _,
        event_state_variables: _,
        evaluation_input_variables: _,
        evaluation_input_derivatives: _,
        event_state_derivatives: _,
        switch_branch_variables: _,
        initialization_prologue_variables: _,
        assignment_steps,
        noise_assignment_steps,
        analog_task_origins: _,
        analog_system_calls: _,
        contribution_sources: _,
        analog_operator_origins: _,
        periodic_derivative_slots: _,
        nested_derivatives: _,
        one_step_proof: _,
        rate_flow: _,
        noise_operators: _,
        noise_moves_at_fixed_bias: _,
        row_charges: _,
        stamp_programs,
        lookup_tables: _,
        internal_nodes: _,
        internal_state_nodes: _,
        branch_sources,
        shorting_switches: _,
        transition_tolerances: _,
        coupled_laplace_tolerances: _,
        laplace_filters: _,
        zi_filters: _,
        zi_filter_definitions,
        noise_process_schema: _,
        noise_sources,
        // Slot indices and statement ordinals; no program of its own.
        reaching_snapshots: _,
    } = model;

    for parameter in parameters.iter_mut() {
        for program in parameter
            .default_program
            .iter_mut()
            .chain(parameter.min_program.iter_mut())
            .chain(parameter.max_program.iter_mut())
            .chain(parameter.exclude_programs.iter_mut())
            .chain(
                parameter
                    .intervals
                    .iter_mut()
                    .flat_map(|i| i.expressions_mut()),
            )
        {
            visit(program);
        }
    }

    for source in branch_sources {
        if let Some(program) = &mut source.equation_abstol {
            visit(program);
        }
    }
    for steps in [assignment_steps, noise_assignment_steps] {
        visit_assignment_steps_mut(steps, visit);
    }

    for stamp in stamp_programs.iter_mut() {
        visit(&mut stamp.value_program);
        if let Some(program) = &mut stamp.limiter_correction {
            visit(program);
        }
        if let Some(condition) = stamp.static_condition.as_mut() {
            visit(condition);
        }
        for entry in stamp
            .jacobian_programs
            .iter_mut()
            .chain(stamp.reactive_jacobians.iter_mut())
        {
            visit(&mut entry.program);
        }
    }

    for definition in zi_filter_definitions.iter_mut() {
        for polynomial in [&mut definition.numerator, &mut definition.denominator] {
            match polynomial {
                CompiledZiPolynomial::Coefficients(programs) => {
                    for program in programs.iter_mut() {
                        visit(program);
                    }
                }
                CompiledZiPolynomial::Roots(pairs) => {
                    for (real, imaginary) in pairs.iter_mut() {
                        visit(real);
                        visit(imaginary);
                    }
                }
            }
        }
        visit(&mut definition.period);
        visit(&mut definition.first_transition);
    }

    for source in noise_sources.iter_mut() {
        visit(&mut source.psd_program);
        if let Some(program) = source.exponent_program.as_mut() {
            visit(program);
        }
        for injection in source.injections.iter_mut() {
            visit(&mut injection.gain_program);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derivative_cannot_borrow_another_equations_history() {
        let source = "module ownership(p,q); inout p,q; electrical p,q; analog begin I(q)<+ddt(V(q)); I(p)<+hypot(1+ddt(V(p)),2+ddt(V(q))); end endmodule";
        let compiler = crate::VerilogACompiler::default();
        let mut report = compiler.compile_runtime(source, None).unwrap();
        let artifact = &report.canonical_ir;
        // Rechecking valid repeated reads must be idempotent.
        assert_eq!(
            renumber_state_slots_to_canonical_sites(
                &mut report.model,
                &artifact.hir,
                &artifact.mir,
            )
            .unwrap(),
            0
        );
        let foreign_slot = report.model.stamp_programs[0]
            .value_program
            .instructions
            .iter()
            .find_map(|instruction| CanonicalStateOperator::Ddt.bytecode_slot(instruction))
            .unwrap();
        let program = &mut report.model.stamp_programs[1].jacobian_programs[0].program;
        let instruction = program
            .instructions
            .iter_mut()
            .find(|instruction| matches!(instruction, Instruction::DdtState(_)))
            .unwrap();
        *instruction = Instruction::DdtState(foreign_slot);
        assert!(
            renumber_state_slots_to_canonical_sites(
                &mut report.model,
                &artifact.hir,
                &artifact.mir,
            )
            .is_err(),
            "a known slot still has to belong to this equation's source sites"
        );
    }

    /// A mapping that renumbers one family and nothing else.
    fn mapping(family: CanonicalStateFamily, pairs: &[(usize, u32)]) -> StateSlotMapping {
        let mut mapping = StateSlotMapping::default();
        for &(emitted, site) in pairs {
            // Keyed by the site rather than by position: two emissions of one
            // site carry one `ExprId`, which is the whole point of the
            // numbering.
            mapping
                .map
                .insert((family, emitted), (ExprId::new(site), site));
            mapping.allocated.insert((family, emitted));
        }
        mapping
    }

    #[test]
    fn an_identity_map_leaves_a_compiled_array_alone() {
        let mapping = mapping(CanonicalStateFamily::LookupTable, &[(0, 0), (1, 1)]);
        let mut items = vec!["first", "second"];
        permute(
            CanonicalStateFamily::LookupTable,
            &mapping,
            "module",
            &mut items,
        )
        .expect("an identity permutation applies");
        assert_eq!(items, vec!["first", "second"]);
    }

    #[test]
    fn a_renumbered_family_moves_the_data_it_names() {
        let mapping = mapping(CanonicalStateFamily::LaplaceFilter, &[(0, 1), (1, 0)]);
        let mut items = vec!["first", "second"];
        permute(
            CanonicalStateFamily::LaplaceFilter,
            &mapping,
            "module",
            &mut items,
        )
        .expect("a swap applies");
        assert_eq!(
            items,
            vec!["second", "first"],
            "entry 0 renumbers to slot 1, so the instruction now reading slot 1 must find it"
        );
    }

    #[test]
    fn two_entries_renumbering_to_one_slot_refuse_rather_than_drop_one() {
        let mapping = mapping(CanonicalStateFamily::ZiFilter, &[(0, 0), (1, 0)]);
        let mut items = vec!["first", "second"];
        let error = permute(
            CanonicalStateFamily::ZiFilter,
            &mapping,
            "collider",
            &mut items,
        )
        .expect_err("two entries cannot share one compiled slot");
        assert!(
            matches!(
                error,
                StateRenumberingError::BackedArrayNotPermutable { ref module, .. }
                    if module == "collider"
            ),
            "{error}"
        );
    }

    #[test]
    fn a_site_slot_past_the_compiled_entries_refuses() {
        let mapping = mapping(CanonicalStateFamily::LookupTable, &[(0, 4)]);
        let mut items = vec!["only"];
        let error = permute(
            CanonicalStateFamily::LookupTable,
            &mapping,
            "outsider",
            &mut items,
        )
        .expect_err("a canonical slot outside the array cannot be filled");
        assert!(
            matches!(
                error,
                StateRenumberingError::BackedArrayNotPermutable { ref detail, .. }
                    if detail.contains('4')
            ),
            "{error}"
        );
    }

    #[test]
    fn every_defect_names_the_module_it_refuses() {
        let module = "refused";

        let mut unpairable = StateSlotMapping::default();
        unpairable.mismatches.push("stamp[0].value: too few".into());
        assert!(matches!(
            unpairable.refusal(module),
            Some(StateRenumberingError::PairingIncomplete { .. })
        ));

        let mut conflicting = StateSlotMapping::default();
        conflicting.conflicts.push("slot 0 twice".into());
        assert!(matches!(
            conflicting.refusal(module),
            Some(StateRenumberingError::SlotClaimedTwice { .. })
        ));

        let mut unnumbered = StateSlotMapping::default();
        unnumbered.unnumbered.push("site 7 unnumbered".into());
        assert!(matches!(
            unnumbered.refusal(module),
            Some(StateRenumberingError::SiteNotNumbered { .. })
        ));

        let mut unclaimed = StateSlotMapping::default();
        unclaimed
            .allocated
            .insert((CanonicalStateFamily::Integration, 3));
        assert!(matches!(
            unclaimed.refusal(module),
            Some(StateRenumberingError::SlotUnclaimed {
                family: CanonicalStateFamily::Integration,
                slot: 3,
                ..
            })
        ));

        // A program carrying state with no canonical root is not by itself a
        // refusal: a reactive Jacobian's table-lookup slot is claimed by the
        // equation's own value program, and the unreached tally is what
        // decides whether anything was left behind.
        let mut unrooted = StateSlotMapping::default();
        unrooted
            .unrooted
            .push("reactive-derivative stamp[0]: carries table_model state".into());
        assert!(unrooted.refusal(module).is_none());
    }

    #[test]
    fn a_clean_mapping_refuses_nothing() {
        let mapping = mapping(CanonicalStateFamily::Integration, &[(0, 0), (1, 0)]);
        assert!(mapping.refusal("clean").is_none());
        assert_eq!(
            mapping.moved(),
            1,
            "emitted slot 1 belongs to site slot 0, so exactly one pair moves"
        );
    }
}

fn visit_assignment_steps_mut(
    steps: &mut [AssignmentStep],
    visit: &mut impl FnMut(&mut BytecodeProgram),
) {
    for step in steps.iter_mut() {
        match step {
            AssignmentStep::Initialization { body, .. } => visit_assignment_steps_mut(body, visit),
            AssignmentStep::Task(task) => task.expressions_mut().for_each(&mut *visit),
            AssignmentStep::Assign(assignment) => visit(&mut assignment.program),
            AssignmentStep::AssignIndexed { index, value, .. } => {
                visit(value);
                visit(index);
            }
            AssignmentStep::Loop { condition, body } => {
                visit(condition);
                visit_assignment_steps_mut(body, visit);
            }
        }
    }
}
