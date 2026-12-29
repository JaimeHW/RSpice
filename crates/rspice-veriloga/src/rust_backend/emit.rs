//! Emitting Rust from a [`CfgFunction`].
//!
//! The blocks go back to being `if`/`else` and `loop`. That is not a
//! concession — it is the point. A `match` on a block index would be correct
//! and would defeat the whole exercise: the reason control flow survived to
//! here is so the generated code can skip work, and a dispatch loop asks the
//! optimiser to rediscover a shape this pass already knows.
//!
//! ## Only the shapes the pipeline produces
//!
//! Every graph reaching this emitter came from [`super::super::canonical_ir::cfg_lower`],
//! which builds diamonds for conditionals and a header/body/exit triple for
//! loops; the derivative and simplification passes add values but never edges.
//! So the emitter recognises exactly those two shapes and reports anything else
//! rather than falling back to a dispatch loop. An unstructured graph here would
//! mean an earlier pass had rewritten control flow, which is worth a loud
//! failure rather than slow code.
//!
//! ## Merges become bindings
//!
//! A one-value straight-line diamond is an `if` expression. Multi-value or
//! nested diamonds retain declaration plus edge assignment, and loop-carried
//! parameters remain mutable bindings. Rust's definite-assignment and type
//! analyses therefore continue to check the properties SSA maintained by
//! construction without making the common one-value merge three statements.
//!
//! ## Predicates stay predicates
//!
//! Boolean CFG values emit as Rust `bool`. Numeric `0.0`/`1.0` conversions are
//! written only where a predicate enters arithmetic or a scalar cache; real
//! values entering control flow are tested against zero. Keeping that boundary
//! explicit preserves the semantics used by
//! [`super::super::canonical_ir::cfg_eval`] without making every comparison an
//! `if` expression that Rust immediately has to turn back into a predicate.
//!
//! ## Derivatives are scalar-or-packed, and that is where the size went
//!
//! A one-lane derivative emits as plain `f64`; widths two through thirty-two
//! use fixed loop-free runtime newtypes (`L2` through `L32`). Larger future
//! shapes retain the shared runtime's const-generic `Lanes<N>` fallback.
//! The elementwise rules emit as `a + b` and `a * s` — one line each, whatever
//! `N` is. That is the whole reason the IR packs: fully scalarised derivatives
//! cost a line per lane, and the wide MOSFETs carry a hundred thousand of them.
//! The one-lane exception removes an otherwise pointless array wrapper without
//! multiplying any expression. The newtype exists so wider lines are operators
//! rather than calls, which is worth another third of the bytes; `rustc`
//! promotes the small fixed array inside it to registers, so none of this is a
//! loop at run time.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

use crate::canonical_ir::cfg::{
    CfgBinaryOp, CfgFunction, CfgIntegerBitwiseOp, CfgTerminator, CfgUnaryOp, CfgValueKind,
    CfgValueType,
};
use crate::canonical_ir::schedule::immediate_post_dominators;
use crate::canonical_ir::{BlockId, ValueId};

/// Pack only adjacent, independent Rust statements from the same block.
/// An intervening capture, effect, or branch changes the output position
/// and forces a new line. No statement is moved, buffered, or rewritten.
#[derive(Default)]
struct BindingLine {
    start: usize,
    end: usize,
    count: usize,
}

impl BindingLine {
    fn write(&mut self, source: &mut String, text: &str) {
        let adjacent = self.count > 0 && self.end == source.len();
        if adjacent && self.count < 8 && source.len() - self.start - 1 + text.len() <= 96 {
            source.pop(); // the preceding binding's newline
        } else {
            self.start = source.len();
            self.count = 0;
        }
        source.push_str(text);
        source.push('\n');
        self.end = source.len();
        self.count += 1;
    }
}

/// Compact lexical indentation in generated code whose string literals escape
/// embedded newlines. These bodies are outside ordinary `rustfmt` traversal.
pub(super) fn compact_generated_indentation(source: &str) -> String {
    let mut compact = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        let mut columns = 0usize;
        let mut prefix_bytes = 0usize;
        for byte in content.bytes() {
            match byte {
                b' ' => columns = columns.saturating_add(1),
                b'\t' => columns = columns.saturating_add(4),
                _ => break,
            }
            prefix_bytes += 1;
        }
        compact.extend(std::iter::repeat_n('\t', columns / 4));
        compact.extend(std::iter::repeat_n(' ', columns % 4));
        compact.push_str(&content[prefix_bytes..]);
        if line.ends_with('\n') {
            compact.push('\n');
        }
    }
    compact
}

/// How a generated device body returns to its caller on cancellation.
/// The evaluation context records the error before any of these exits.
#[derive(Debug, Clone, Copy)]
pub enum LoopAbortExit {
    Evaluation,
    Preprocess(usize),
    Noise,
}

/// What the emitted body expects to find in scope.
///
/// Held as names rather than baked in so the same emitter serves the generated
/// device, a standalone test program, and whatever the runtime path ends up
/// wanting, without a second copy of the value rules.
#[derive(Debug, Clone)]
pub struct EmitBindings {
    pub parameters: String,
    pub parameter_given: String,
    /// One flag per external terminal: whether the instance's card connects
    /// it, as `$port_connected` answers.
    pub port_connected: String,
    pub event_state: String,
    pub node_potentials: String,
    pub branch_flows: String,
    pub branch_unknown_flows: String,
    pub temperature: String,
    pub thermal_voltage: String,
    pub thermal_voltage_per_kelvin: String,
    pub multiplicity: String,
    pub time: String,
    pub ddt: String,
    pub ddt_derivative: String,
    /// Dense generated state slots keyed by source operator id.
    pub ddt_slots: HashMap<crate::canonical_ir::ExprId, usize>,
    /// Where the load records each derivative of a `ddt` site's operand, by
    /// source operator id and derivative lane; empty outside a load.
    pub charge_places: HashMap<crate::canonical_ir::ExprId, HashMap<u32, usize>>,
    /// The `ddt` sites a periodic solver carries as unknowns of its own,
    /// keyed by source operator id, to their index among the carried sites.
    /// Each evaluates at the output the context's periodic frame supplies,
    /// when it has one.
    pub periodic_ddt: HashMap<crate::canonical_ir::ExprId, usize>,
    pub periodic_idt: HashMap<crate::canonical_ir::ExprId, usize>,
    pub idt: String,
    pub idt_slots: HashMap<crate::canonical_ir::ExprId, usize>,
    pub filter_slots: HashMap<crate::canonical_ir::ExprId, usize>,
    pub frozen_filters: bool,
    pub idt_scale: String,
    pub idt_derivative: String,
    pub idtmod: String,
    pub idtmod_state: String,
    pub idtmod_slots: HashMap<crate::canonical_ir::ExprId, usize>,
    pub idtmod_derivative: String,
    pub idtmod_initial: String,
    pub idtmod_branch_derivative: String,
    /// The stateful `last_crossing` evaluator and its detector slots.
    pub cross_slots: HashMap<crate::canonical_ir::ExprId, usize>,
    pub last_crossing: String,
    /// Called as `analysis("dc")`.
    pub analysis: String,
    /// Required query; called as `simparam_required("gmin")`.
    pub simparam_required: String,
    /// Availability query; called as `has_simparam("gmin")`.
    pub simparam_present: String,
    /// Called as `limit(operator, proposed, candidate)`.
    pub limit: String,
    pub limit_slots: HashMap<crate::canonical_ir::ExprId, usize>,
    /// Called as `limit_previous(operator, proposed)`.
    pub limit_previous: String,
    /// Indexed as `staged[slot]` — what coarser invalidation stages cached.
    pub staged: String,
    /// What each [`CfgValueKind::Outer`] index reads: an expression over
    /// names the surrounding code already has in scope. The body's own names
    /// step around every name these mention, so none is shadowed.
    pub outer: Vec<String>,
    /// Ordered `$finish` callback `(site, time, diagnostic_level) -> ()`.
    /// The owner journals calls and retains any task evaluation error.
    pub analog_finish: String,
    /// Checked integer result callback; the owner retains evaluation failures.
    pub integer_result: String,
    pub array_index: String,
    /// Checked snapshot read `(inputs, zero_based_index, base, len)`; retains failures.
    pub evaluation_input_indexed: String,
    /// Checked derivative callback; the owner retains operand or derivative failures.
    pub checked_value: String,
    pub discrete_value: String,
    /// Generated device methods have a `ctx` abort hook. Standalone CFG
    /// consumers can omit it when they have no simulator context.
    pub loop_abort_exit: Option<LoopAbortExit>,
}

impl Default for EmitBindings {
    fn default() -> Self {
        Self {
            parameters: "parameters".into(),
            parameter_given: "parameter_given".into(),
            port_connected: "port_connected".into(),
            event_state: "event_state".into(),
            node_potentials: "node_potentials".into(),
            branch_flows: "branch_flows".into(),
            branch_unknown_flows: "branch_unknown_flows".into(),
            temperature: "temperature".into(),
            thermal_voltage: "thermal_voltage".into(),
            thermal_voltage_per_kelvin: "thermal_voltage_per_kelvin".into(),
            multiplicity: "multiplicity".into(),
            time: "time".into(),
            analog_finish: "analog_finish".into(),
            integer_result: "integer_result".into(),
            array_index: "checked_array_index".into(),
            evaluation_input_indexed: "checked_evaluation_input_indexed".into(),
            checked_value: "checked_derivative_value".into(),
            loop_abort_exit: None,
            discrete_value: "checked_discrete_value".into(),
            ddt: "ddt".into(),
            ddt_derivative: "ddt_derivative".into(),
            ddt_slots: HashMap::new(),
            charge_places: HashMap::new(),
            periodic_ddt: HashMap::new(),
            periodic_idt: HashMap::new(),
            idt: "idt".into(),
            idt_slots: HashMap::new(),
            filter_slots: HashMap::new(),
            frozen_filters: false,
            idt_scale: "idt_scale".into(),
            idt_derivative: "idt_derivative".into(),
            idtmod: "idtmod".into(),
            idtmod_state: "idtmod_state".into(),
            idtmod_slots: HashMap::new(),
            idtmod_derivative: "idtmod_derivative".into(),
            idtmod_initial: "idtmod_initial".into(),
            idtmod_branch_derivative: "idtmod_branch_derivative".into(),
            cross_slots: HashMap::new(),
            last_crossing: "last_crossing".into(),
            analysis: "analysis".into(),
            simparam_required: "simparam_required".into(),
            simparam_present: "has_simparam".into(),
            limit: "limit".into(),
            limit_slots: HashMap::new(),
            limit_previous: "limit_previous".into(),
            staged: "staged".into(),
            outer: Vec::new(),
        }
    }
}

pub(super) fn analysis_expression(binding: &str, name: &str) -> String {
    match name {
        "__rspice_initial_step" => "ctx.analysis_initial_step()".into(),
        "__rspice_final_step" => "ctx.analysis_final_step()".into(),
        _ => format!("{binding}({name:?})"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmitError {
    /// A shape the structured emitter does not recognise. Always an earlier
    /// pass's doing, never a model's.
    UnstructuredControlFlow(BlockId),
    /// A `ddx` that the derivative pass should have resolved.
    UnresolvedDdx(ValueId),
    /// A discrete-domain value reached the analog emitter.
    ///
    /// This emitter writes `f64` arithmetic against the solver's ABI. A
    /// four-state value has no `f64` that means the same thing, so there is
    /// nothing to emit and emitting anything would be a wrong number rather
    /// than a missing feature. `ModelPlan::build` refuses a module carrying a
    /// process before it reaches here; this is the backstop.
    DigitalValueInAnalogEmitter(ValueId),
    /// A stateful analog operator whose accepted history this backend does not
    /// own, named by the operator the source wrote.
    ///
    /// The canonical level represents `idtmod`, `absdelay`, and `slew`;
    /// running one needs the history queues and the
    /// speculative-candidate discipline that the VM, the native JIT and the
    /// WebAssembly JIT keep. `ModelPlan::build` refuses a module carrying one
    /// before it reaches here; this is the backstop that makes silently
    /// emitting a stateless approximation impossible rather than merely
    /// unlikely.
    UnsupportedStatefulOperator {
        value: ValueId,
        operator: &'static str,
    },
    /// A frozen contribution-current probe reached the generated emitter.
    ///
    /// [`CfgValueKind::ContributedCurrent`] exists for a consumer that keeps
    /// the shipped route's per-contribution current storage and reads a
    /// completed contribution out of it. This backend has no such storage — it
    /// computes every equation of the module itself — which is why its lowering
    /// mode inlines the contribution instead and never emits this kind. Meeting
    /// one here means the CFG was lowered for the wrong consumer, and inventing
    /// a value for it would silently freeze a quantity this backend is able to,
    /// and is required to, differentiate through.
    ContributedCurrentInGeneratedEmitter(ValueId),
}

impl std::fmt::Display for EmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnstructuredControlFlow(block) => {
                write!(
                    f,
                    "{block} is not a diamond or a loop the emitter can reform"
                )
            }
            Self::UnresolvedDdx(value) => {
                write!(f, "{value} is a ddx the derivative pass did not resolve")
            }
            Self::DigitalValueInAnalogEmitter(value) => write!(
                f,
                "{value} is a discrete-domain value and has no analog form to emit"
            ),
            Self::UnsupportedStatefulOperator { value, operator } => write!(
                f,
                "{value} is a stateful {operator} unsupported by the direct generated-Rust runtime"
            ),
            Self::ContributedCurrentInGeneratedEmitter(value) => write!(
                f,
                "{value} is a frozen contribution-current probe, which belongs to the executable \
                 lowering and has no storage in the generated-Rust runtime"
            ),
        }
    }
}

impl std::error::Error for EmitError {}

/// Collect only the free math helpers used by the completed evaluators.
/// Intermediate imports retain the ordering of the generated runtime bindings.
pub(super) fn math_runtime_imports(
    bodies: &[&str],
    intermediate: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut imports = Vec::new();
    for (helper, import) in [
        ("muldiv", "arithmetic::product_div as muldiv"),
        ("dot2q", "arithmetic::product_sum_div as dot2q"),
        ("remainder_quotient", "arithmetic::remainder_quotient"),
        ("sum_products_div", "arithmetic::sum_products_div"),
        ("lanesq", "arithmetic::sum_products_div_lanes as lanesq"),
    ] {
        let call = format!("{helper}(");
        if bodies.iter().any(|source| {
            source.match_indices(&call).any(|(index, _)| {
                index == 0
                    || !matches!(source.as_bytes()[index - 1], b'.' | b'_' | b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9')
            })
        }) {
            imports.push(import.to_string());
        }
    }
    imports.extend(intermediate);
    for helper in [
        "rspice_limexp",
        "rspice_limited_exp",
        "rspice_limited_exp_derivative",
        "evaluate_generated_idtmod_initial",
        "evaluate_generated_idtmod_branch_derivative",
    ] {
        if bodies
            .iter()
            .any(|source| source.contains(&format!("{helper}(")))
        {
            imports.push(helper.to_string());
        }
    }
    if bodies
        .iter()
        .any(|source| source.contains("GeneratedIdtModCandidateError"))
    {
        imports.push("GeneratedIdtModCandidateError".into());
    }
    imports
}

/// Emit the body of a function computing `outputs`.
///
/// The returned source is statements, not a complete item: the caller supplies
/// the signature and whatever the bindings name. `outputs` come back as the
/// expressions that read them.
pub fn emit_body(
    function: &CfgFunction,
    outputs: &[ValueId],
    bindings: &EmitBindings,
) -> Result<(String, Vec<String>), EmitError> {
    let mut emitter = Emitter::new(function, outputs, bindings);
    emitter.plan_emission_liveness(outputs);
    let uses = emitter.plan_inlining(outputs);
    emitter.plan_names(&uses);
    drop(uses);
    emitter.leaves()?;
    // Captures are declared between the leaves and the body: they have to be in
    // scope for the whole body, and which of them are needed is only known once
    // the body has been walked, so the text is spliced in afterwards.
    let splice = emitter.source.len();
    emitter.block(function.entry, None, 1)?;
    if let Some(outlines) = emitter.outlines.take() {
        outlines.finish(&mut emitter.source);
    }
    let declarations = emitter.capture_declarations();
    emitter.source.insert_str(splice, &declarations);
    let names = outputs
        .iter()
        .map(|value| emitter.output_name(*value))
        .collect();
    Ok((emitter.source, names))
}

/// Which values of `function` a body emitted for `outputs` computes: what
/// the outputs read, and the conditions of the branches that decide any of
/// it. The canonical function still names conditions whose arms compute
/// nothing wanted; the emitted body does not evaluate those.
pub(super) fn emitted_values(function: &CfgFunction, outputs: &[ValueId]) -> Vec<bool> {
    let bindings = EmitBindings::default();
    let mut emitter = Emitter::new(function, outputs, &bindings);
    emitter.plan_emission_liveness(outputs);
    emitter.emitted
}

pub const MAX_FIXED_LANE_WIDTH: usize = 32;

/// Runtime constructor/type name for a packed derivative width.
pub(super) fn lane_type_name(width: usize) -> String {
    if (2..=MAX_FIXED_LANE_WIDTH).contains(&width) {
        format!("L{width}")
    } else {
        "Lanes".to_string()
    }
}

/// Exact packed-lane runtime imports needed by one emitted CFG function.
pub(super) fn lane_runtime_types(function: &CfgFunction) -> BTreeSet<String> {
    function
        .values
        .iter()
        .filter_map(|value| function.lanes_of(value.id))
        .map(<[u32]>::len)
        .filter(|width| *width > 1)
        .map(lane_type_name)
        .collect()
}

/// The helpers emitted arithmetic calls, for a direct-rustc emitter program.
///
/// Generated model crates import these from `rspice-veriloga-runtime`. This
/// includes the same runtime source, and stands in panicking forms for the
/// checks a generated model reports through its evaluation context. Pass
/// `--extern fpmath=<rlib>` from the workspace's locked fpmath package.
pub const RUNTIME_PRELUDE: &str = concat!(
    "mod math {\n",
    include_str!("../../../rspice-veriloga-runtime/src/math.rs"),
    "\n}\npub use math::PortableMath;\n",
    "mod arithmetic {\n",
    include_str!("../../../rspice-veriloga-runtime/src/arithmetic/scalar.rs"),
    "\n}\n#[allow(unused_imports)] use arithmetic::{product_div as muldiv, product_sum_div as dot2q, remainder_quotient, sum_products_div, sum_products_div_lanes as lanesq};\n",
    "mod integer {\n",
    include_str!("../../../rspice-veriloga-runtime/src/integer.rs"),
    "\n}\nmod array_index {\n",
    include_str!("../../../rspice-veriloga-runtime/src/array_index.rs"),
    "\n}\nmod lanes {\n",
    include_str!("../../../rspice-veriloga-runtime/src/lanes.rs"),
    "\n}\nmod limexp {\n",
    include_str!("../../../rspice-veriloga-runtime/src/limexp.rs"),
    "\n}\n#[allow(unused_imports)] use lanes::*;\n#[allow(unused_imports)] use limexp::*;\n",
    r#"
fn checked_derivative_value(primal: f64, derivative: f64) -> f64 {
    assert!(primal.is_finite(), "ddx operand is not finite");
    assert!(derivative.is_finite(), "ddx derivative is not finite");
    derivative
}
fn checked_discrete_value(validity: f64, value: f64) -> f64 {
    array_index::checked_discrete_value(validity, value)
        .expect("standalone generated discrete input must be valid")
}
fn checked_array_index(raw: f64, len: usize, lower: i64) -> f64 {
    array_index::checked_array_slot(raw, 0, len, lower)
        .expect("standalone generated array index must be valid") as f64
}
fn checked_evaluation_input_indexed(inputs: &[f64], index: f64, base: usize, len: usize) -> f64 {
    let slot = array_index::checked_array_slot(index, base, len, 0)
        .expect("standalone generated evaluation-input index must be valid");
    *inputs.get(slot).expect("standalone generated evaluation input must be available")
}
fn integer_result(result: Result<f64, integer::IntegerRuntimeError>) -> f64 {
    result.expect("standalone generated integer evaluation must be valid")
}
"#
);

/// A step [`Emitter::block`] has still to take.
enum Pending {
    /// Walk the region from `block`, stopping before `stop`.
    Region {
        block: BlockId,
        stop: Option<BlockId>,
        depth: usize,
    },
    /// Assign an edge's arguments to its target's parameters.
    Arguments {
        target: BlockId,
        args: Vec<ValueId>,
        depth: usize,
    },
    /// Continue or close a construct.
    Line { depth: usize, text: String },
    /// Close a conditional whose live join values all belong to this scope.
    EndDiamond {
        start: usize,
        covered: usize,
        join: BlockId,
    },
    /// Lay out a later link of a flat else chain: the link's own
    /// instructions, then its `if`.
    Link { block: BlockId, depth: usize },
}

/// The fewest links an else chain needs before it is emitted flat.
///
/// Nested `if`/`else` is what every ordinary model emits. Only a chain
/// thousands deep, which a right-nested `?:` can be, takes rustc's recursive
/// passes past their stack.
const FLAT_ELSE_CHAIN_LINKS: usize = 64;

/// A run of diamonds, each the whole else arm of the one before.
struct ElseChain {
    /// Each link's branch block and the join its diamond reaches, outermost
    /// first.
    links: Vec<(BlockId, BlockId)>,
    /// Each inner join parameter and the outer join parameter it is handed on
    /// to unchanged, outermost first.
    renames: Vec<(ValueId, ValueId)>,
}

/// Large Newton functions can exhaust the build machine in rustc's MIR
/// passes. A structured if whose only exports are its join parameters is
/// a natural boundary. Return those copies together and let the closure
/// borrow the inputs, including the model's state. No environment or
/// return storage is allocated on the heap.
#[derive(Default)]
struct Outlines {
    covered: usize,
    edits: Vec<(usize, Boundary)>,
}

enum Boundary {
    Enter(String),
    Leave(String),
    Abort,
}

impl Outlines {
    // HiSIM-HV has ~167k Newton values. Splitting at 96 KiB of unoutlined
    // source cuts its largest regions without wrapping ordinary branches.
    const MIN_VALUES: usize = 128 * 1024;
    const MIN_BYTES: usize = 96 * 1024;

    fn finish(mut self, source: &mut String) {
        if self.covered == 0 {
            return;
        }
        // A loop can belong to several nested closures. Thread cancellation
        // back to the top-level evaluation before it reaches the stamper.
        self.edits.sort_by_key(|(at, _)| *at);
        let extra = self
            .edits
            .iter()
            .map(|(_, boundary)| match boundary {
                Boundary::Enter(names) | Boundary::Leave(names) => names.len() + 36,
                Boundary::Abort => 5,
            })
            .sum::<usize>();
        let mut out = String::with_capacity(source.len() + extra);
        let (mut previous, mut depth) = (0, 0usize);
        for (at, boundary) in self.edits {
            out.push_str(&source[previous..at]);
            previous = at;
            match boundary {
                Boundary::Enter(names) => {
                    let _ = writeln!(out, "let Some(({names}))=(||{{");
                    depth += 1;
                }
                Boundary::Leave(names) => {
                    depth -= 1;
                    let exit = if depth == 0 { "" } else { " None" };
                    let _ = writeln!(out, "Some(({names}))\n}})()else{{return{exit};}};");
                }
                Boundary::Abort if depth != 0 => out.push_str(" None"),
                Boundary::Abort => {}
            }
        }
        out.push_str(&source[previous..]);
        *source = out;
    }
}

struct Emitter<'a> {
    outlines: Option<Outlines>,
    function: &'a CfgFunction,
    bindings: &'a EmitBindings,
    source: String,
    declared: HashSet<ValueId>,
    loop_headers: HashSet<BlockId>,
    /// Structured regions are emitted once. A second entry means the
    /// supposed exit was an edge inside the same cycle.
    emitted_loops: HashSet<BlockId>,
    /// Header instructions read in another CFG block need bindings outside
    /// the Rust loop. Header-local predicates retain ordinary `let` bindings.
    loop_header_exports: HashSet<ValueId>,
    /// Immediate post-dominators, which is what a diamond's join is.
    post_dominators: Vec<Option<BlockId>>,
    /// Incoming edge count for each block. Expression-form arms must be owned
    /// by exactly one branch so emitting them lexically cannot duplicate work.
    predecessor_counts: Vec<usize>,
    /// Values that can affect a requested output or necessary control flow.
    ///
    /// Ordinary CFG DCE keeps every branch condition because the CFG still
    /// names it. Slicing a model (especially stamp preprocessing shared with
    /// noise) can leave whole nested diamonds that compute no requested value.
    /// Keeping a second, emission-specific liveness set lets the Rust backend
    /// omit those pure conditions and their operands without mutating the
    /// validated canonical CFG.
    emitted: Vec<bool>,
    /// Branches whose choice can affect an emitted value, plus loop control.
    effectful_branches: HashSet<BlockId>,
    /// Suffixes already known to be too short to flatten.
    short_else_heads: rustc_hash::FxHashSet<BlockId>,
    /// Values emitted at their use rather than bound to a name.
    ///
    /// A compact model is mostly values read exactly once, and binding each of
    /// them costs a line of generated Rust that says nothing. Substituting them
    /// into their one consumer is what the tier this replaces was doing to stay
    /// small, and without it the emitted source is several times larger for no
    /// difference in the compiled code.
    inlined: HashMap<ValueId, String>,
    /// Dense local names for values that survive expression inlining.
    ///
    /// Scheduling keeps stable CFG ids while cutting a function into stages,
    /// leaving large gaps in the ids one emitted Rust body actually names.
    /// Local ordinals preserve every scope and dependency while avoiding those
    /// gaps in source text and in rustc's identifier table.
    names: Vec<String>,
    /// The values the caller asked for.
    wanted: HashSet<ValueId>,
    /// Wanted values that a guarded or looping region defines, and the name
    /// each is copied out into.
    ///
    /// Rust's scoping is lexical and the emitted control flow is real, so a
    /// value bound inside an `if` arm has no name after it. Every other value
    /// in the graph is fine — an operand is read where it is defined or arrives
    /// through a block parameter, which is declared outside the construct —
    /// but a value the *caller* reads has no such path. A stage export is
    /// exactly that: a coarse stage computes something inside a guard and a
    /// finer stage reads it back through a slot.
    ///
    /// The copy starts at zero, which is what a reader sees if the region never
    /// runs. That is unobservable rather than merely convenient: the reader is
    /// control-dependent on the same guard, so its own stage carries a copy of
    /// that guard and only reads the slot on the path that wrote it. A reader
    /// that were *not* control-dependent on it would have been raised into this
    /// value's class by the scheduler and would not be reading a slot at all.
    captured: BTreeMap<ValueId, String>,
}

/// Keep emitted expressions shallow enough for rustc's parser, type checker,
/// and MIR builder. A temporary is SSA, so stopping here changes source shape
/// rather than generated runtime storage.
const MAX_INLINED_EXPRESSION_NODES: usize = 32;

/// Keep short parallel copies allocation-free and avoid comparing every
/// pair of values at a wide conditional join or loop header.
fn edge_copies_overlap(pairs: &[(ValueId, ValueId)]) -> bool {
    if pairs.len() <= 16 {
        return pairs
            .iter()
            .any(|(_, arg)| pairs.iter().any(|(param, _)| param == arg));
    }
    let written: rustc_hash::FxHashSet<_> = pairs.iter().map(|&(param, _)| param).collect();
    pairs.iter().any(|(_, arg)| written.contains(arg))
}

impl<'a> Emitter<'a> {
    fn new(function: &'a CfgFunction, outputs: &[ValueId], bindings: &'a EmitBindings) -> Self {
        Emitter {
            outlines: (function.values.len() >= Outlines::MIN_VALUES
                && matches!(bindings.loop_abort_exit, Some(LoopAbortExit::Evaluation)))
            .then(Outlines::default),
            function,
            bindings,
            source: String::new(),
            declared: HashSet::new(),
            loop_headers: back_edge_targets(function),
            emitted_loops: HashSet::new(),
            loop_header_exports: HashSet::new(),
            post_dominators: immediate_post_dominators(function),
            predecessor_counts: predecessor_counts(function),
            emitted: vec![false; function.values.len()],
            effectful_branches: HashSet::new(),
            short_else_heads: Default::default(),
            inlined: HashMap::new(),
            names: Vec::new(),
            wanted: outputs.iter().copied().collect(),
            captured: BTreeMap::new(),
        }
    }
    /// Find values and control decisions that can affect `outputs`.
    ///
    /// This deliberately starts without branch conditions. A branch becomes
    /// live only when one of its arms carries or computes an already-live
    /// value before the join. Newly-live conditions can themselves flow
    /// through outer diamonds, so the scan iterates to a fixed point. Loops
    /// stay conservative: even an output-free loop controls termination.
    fn plan_emission_liveness(&mut self, outputs: &[ValueId]) {
        let incoming = incoming_block_arguments(self.function);
        let mut worklist = Vec::new();
        for output in outputs {
            mark_live(*output, &mut self.emitted, &mut worklist);
        }
        // Preserve the same checks and detectors as CFG pruning, including
        // the source guard around a discarded result.
        for block in &self.function.blocks {
            for instruction in &block.instructions {
                if crate::canonical_ir::cfg_opt::must_execute(
                    &self.function.value(instruction.result).kind,
                ) {
                    mark_live(instruction.result, &mut self.emitted, &mut worklist);
                }
            }
        }
        propagate_value_liveness(self.function, &incoming, &mut self.emitted, &mut worklist);

        loop {
            let mut changed = false;
            for block in &self.function.blocks {
                let CfgTerminator::Branch {
                    condition,
                    then_target,
                    then_args,
                    else_target,
                    else_args,
                } = &block.terminator
                else {
                    continue;
                };
                if self.effectful_branches.contains(&block.id) {
                    continue;
                }
                let effectful = if self.loop_headers.contains(&block.id) {
                    true
                } else if let Some(join) = self.join_of(block.id) {
                    self.region_has_live_effect(*then_target, then_args, join)
                        || self.region_has_live_effect(*else_target, else_args, join)
                } else {
                    // A branch without a post-dominating join may return or
                    // loop on only one path. Preserve that control behavior.
                    true
                };
                if effectful {
                    self.effectful_branches.insert(block.id);
                    mark_live(*condition, &mut self.emitted, &mut worklist);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
            propagate_value_liveness(self.function, &incoming, &mut self.emitted, &mut worklist);
        }
    }

    /// Whether `start..join` carries or computes an emitted value.
    fn region_has_live_effect(&self, start: BlockId, edge_args: &[ValueId], join: BlockId) -> bool {
        if self.edge_carries_live_value(start, edge_args) {
            return true;
        }
        let mut seen = HashSet::new();
        let mut stack = vec![start];
        while let Some(current) = stack.pop() {
            if current == join || !seen.insert(current) {
                continue;
            }
            if self.loop_headers.contains(&current) {
                return true;
            }
            let block = self.function.block(current);
            if block
                .instructions
                .iter()
                .any(|instruction| self.emitted[usize::from(instruction.result)])
            {
                return true;
            }
            match &block.terminator {
                CfgTerminator::Jump { target, args } => {
                    if self.edge_carries_live_value(*target, args) {
                        return true;
                    }
                    stack.push(*target);
                }
                CfgTerminator::Branch {
                    then_target,
                    then_args,
                    else_target,
                    else_args,
                    ..
                } => {
                    if self.edge_carries_live_value(*then_target, then_args)
                        || self.edge_carries_live_value(*else_target, else_args)
                    {
                        return true;
                    }
                    stack.push(*then_target);
                    stack.push(*else_target);
                }
                // Reaching a function exit before the proposed join changes
                // control behavior and is never an empty region.
                CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {
                    return true;
                }
            }
        }
        false
    }

    fn edge_carries_live_value(&self, target: BlockId, args: &[ValueId]) -> bool {
        self.function
            .block(target)
            .params
            .iter()
            .zip(args)
            .any(|(parameter, _)| self.emitted[usize::from(*parameter)])
    }

    /// Decide which values are substituted into their consumer.
    ///
    /// Read exactly once, defined by an instruction in the same block as that
    /// read, and not itself an output. The same-block rule is what keeps this
    /// from moving work across a branch: a value defined before an `if` and read
    /// inside it would otherwise be evaluated only on one path, which is a
    /// different program when the expression can trap or when the branch is the
    /// hot one.
    fn plan_inlining(&mut self, outputs: &[ValueId]) -> Vec<usize> {
        let mut uses = vec![0usize; self.function.values.len()];
        let mut block_of: Vec<Option<BlockId>> = vec![None; self.function.values.len()];
        // Terminators and the caller name their operands directly rather than
        // through `operand`, so those values must retain bindings.
        let mut must_bind = vec![false; self.function.values.len()];
        // A widen can spell one input once per held lane. Its deliberately
        // coarse use count below is enough to prevent one-use inlining, but not
        // exact enough for the source-cost calculation used for constants.
        let mut expanded_use = vec![false; self.function.values.len()];
        // The one reader, recorded as it is counted: searching for it per
        // candidate would be quadratic, and these graphs run to hundreds of
        // thousands of values.
        let mut reader_of: Vec<Option<ValueId>> = vec![None; self.function.values.len()];
        for value in &self.function.values {
            if !self.emitted[usize::from(value.id)] {
                continue;
            }
            // A widen names each held source lane once. Substituting a
            // multi-lane expression into it would therefore emit that
            // expression repeatedly; a scalar source still appears only once
            // and remains safe to inline.
            let repeated_widen = match value.kind {
                CfgValueKind::LaneWiden { input } => self
                    .function
                    .lanes_of(input)
                    .is_some_and(|lanes| lanes.len() > 1),
                _ => false,
            };
            if repeated_widen {
                if let CfgValueKind::LaneWiden { input } = value.kind {
                    expanded_use[usize::from(input)] = true;
                }
            }
            let weight = usize::from(repeated_widen) + 1;
            for operand in value.kind.operands() {
                uses[usize::from(operand)] += weight;
                reader_of[usize::from(operand)] = Some(value.id);
            }
        }
        for block in &self.function.blocks {
            for instruction in &block.instructions {
                if !self.emitted[usize::from(instruction.result)] {
                    continue;
                }
                block_of[usize::from(instruction.result)] = Some(block.id);
            }
            match &block.terminator {
                CfgTerminator::Jump { args, .. } => {
                    for arg in args {
                        if !self.emitted[usize::from(*arg)] {
                            continue;
                        }
                        uses[usize::from(*arg)] += 1;
                        must_bind[usize::from(*arg)] = true;
                    }
                }
                CfgTerminator::Branch {
                    condition,
                    then_args,
                    else_args,
                    ..
                } => {
                    if self.effectful_branches.contains(&block.id) {
                        uses[usize::from(*condition)] += 1;
                        must_bind[usize::from(*condition)] = true;
                    }
                    for arg in then_args.iter().chain(else_args) {
                        if !self.emitted[usize::from(*arg)] {
                            continue;
                        }
                        uses[usize::from(*arg)] += 1;
                        must_bind[usize::from(*arg)] = true;
                    }
                }
                CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {}
            }
        }
        if !self.loop_headers.is_empty() {
            for block in &self.function.blocks {
                let mut read = |value: ValueId| {
                    if self.emitted[usize::from(value)]
                        && block_of[usize::from(value)].is_some_and(|definition| {
                            definition != block.id && self.loop_headers.contains(&definition)
                        })
                    {
                        self.loop_header_exports.insert(value);
                    }
                };
                for instruction in &block.instructions {
                    if self.emitted[usize::from(instruction.result)] {
                        for operand in self.function.value(instruction.result).kind.operands() {
                            read(operand);
                        }
                    }
                }
                match &block.terminator {
                    CfgTerminator::Jump { args, .. } => args.iter().copied().for_each(&mut read),
                    CfgTerminator::Branch {
                        condition,
                        then_args,
                        else_args,
                        ..
                    } => {
                        if self.effectful_branches.contains(&block.id) {
                            read(*condition);
                        }
                        then_args
                            .iter()
                            .chain(else_args)
                            .copied()
                            .for_each(&mut read);
                    }
                    CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {}
                }
            }
        }
        // An output is read by the caller, which no operand list records.
        for output in outputs {
            uses[usize::from(*output)] += 2;
            must_bind[usize::from(*output)] = true;
        }

        // Pure leaves can be substituted when their sole reader is an ordinary
        // value. Unlike arithmetic, this moves no potentially trapping work
        // across a branch. Calls such as `$simparam` and `$analysis` remain
        // bindings because caller-provided implementations need not be pure.
        for value in &self.function.values {
            let index = usize::from(value.id);
            if !self.emitted[index] {
                continue;
            }
            let single_use_leaf = uses[index] == 1
                && reader_of[index].is_some()
                && Self::is_inlineable_leaf(&value.kind);
            let cheaper_constant = !must_bind[index]
                && !expanded_use[index]
                && self
                    .constant_leaf_expression_len(value.id)
                    .is_some_and(|length| constant_inlining_saves_source(length, uses[index]));
            let outer_read = !must_bind[index] && matches!(value.kind, CfgValueKind::Outer(_));
            if block_of[index].is_none() && (single_use_leaf || cheaper_constant || outer_read) {
                // Marked now, filled in by `leaves` in value-id order.
                self.inlined.insert(value.id, String::new());
            }
        }

        for block in &self.function.blocks {
            for instruction in &block.instructions {
                let result = instruction.result;
                if !self.emitted[usize::from(result)] {
                    continue;
                }
                if uses[usize::from(result)] != 1 {
                    continue;
                }
                // These calls borrow a mutable history closure. Substituting
                // one into another can both reorder state effects and emit
                // an illegal nested borrow, such as ddt(outer, ddt(inner, x)).
                // Keep their SSA bindings; ordinary arithmetic still inlines.
                let kind = &self.function.value(result).kind;
                if kind.state_site().is_some()
                    || crate::canonical_ir::cfg_opt::checks_input(kind)
                    || matches!(
                        kind,
                        CfgValueKind::AnalogCounter { .. }
                            | CfgValueKind::AnalogTask(_)
                            | CfgValueKind::AnalogFileOpen { .. }
                            | CfgValueKind::Binary {
                                op: CfgBinaryOp::CheckedValue,
                                ..
                            }
                    )
                {
                    continue;
                }
                let same_block = reader_of[usize::from(result)]
                    .and_then(|reader| block_of[usize::from(reader)])
                    .is_some_and(|defined_in| defined_in == block.id);
                if same_block {
                    // Marked now, filled in when the instruction is reached.
                    self.inlined.insert(result, String::new());
                }
            }
        }

        // One-use substitution is source-efficient, but left unbounded it can
        // turn a long arithmetic chain into a single 16-kilobyte Rust
        // expression. Keep the expansion under a fixed node budget and let an
        // ordinary SSA binding cut the tree when it would cross that boundary.
        // CFG values are created after their operands; a forward reference is
        // treated conservatively as over budget if a future transformation ever
        // changes that invariant.
        let mut expanded_nodes = vec![1usize; self.function.values.len()];
        for value in &self.function.values {
            if !self.inlined.contains_key(&value.id) {
                continue;
            }
            let index = usize::from(value.id);
            let mut nodes = 1usize;
            for operand in value.kind.operands() {
                let operand_index = usize::from(operand);
                if operand_index >= index {
                    nodes = MAX_INLINED_EXPRESSION_NODES + 1;
                    break;
                }
                // Count textual substitutions, not just CFG edges. The
                // NaN-aware min/max template spells both operands three
                // times, so a chain of single-use maxima can otherwise
                // triple the emitted source at every step.
                let copies = match value.kind {
                    CfgValueKind::Binary {
                        op: CfgBinaryOp::Min | CfgBinaryOp::Max,
                        ..
                    } => 3,
                    CfgValueKind::Binary {
                        op: CfgBinaryOp::ExpTail,
                        left,
                        ..
                    } if left == operand => 2,
                    CfgValueKind::PeriodicSiteOutput { .. } => 2,
                    _ => 1,
                };
                let cost = if self.inlined.contains_key(&operand) {
                    expanded_nodes[operand_index]
                } else {
                    1
                };
                nodes = nodes.saturating_add(cost.saturating_mul(copies));
            }
            if nodes > MAX_INLINED_EXPRESSION_NODES {
                self.inlined.remove(&value.id);
            } else {
                expanded_nodes[index] = nodes;
            }
        }
        uses
    }

    fn plan_names(&mut self, uses: &[usize]) {
        self.names = vec![String::new(); self.function.values.len()];
        // Names the outer reads spell, which a local of the same name would
        // shadow.
        let taken: HashSet<&str> = self
            .bindings
            .outer
            .iter()
            .flat_map(|read| read.split(|c: char| !c.is_ascii_alphanumeric() && c != '_'))
            .collect();
        // Give the shortest names to values spelled most often. The stable
        // sort keeps source order for ties, and the declaration order,
        // operands and control flow emitted below are unchanged.
        let mut locals: Vec<_> = self
            .function
            .values
            .iter()
            .filter(|value| {
                self.emitted[usize::from(value.id)] && !self.inlined.contains_key(&value.id)
            })
            .map(|value| usize::from(value.id))
            .collect();
        if locals.len() > 26 {
            locals.sort_by_key(|&index| std::cmp::Reverse(uses[index]));
        }
        let mut ordinal = 0usize;
        for index in locals {
            let mut name = compact_local_name(ordinal);
            while reserved_binding(&name) || taken.contains(name.as_str()) {
                ordinal += 1;
                name = compact_local_name(ordinal);
            }
            self.names[index] = name;
            ordinal += 1;
        }
    }

    fn value_name(&self, value: ValueId) -> &str {
        let name = &self.names[usize::from(value)];
        debug_assert!(
            !name.is_empty(),
            "inlined value {value} has no local binding"
        );
        name
    }

    /// Bind every value no block defines.
    ///
    /// Constants, parameters, and node potentials belong to no block by design
    /// — every block may read them and none owns them — so nothing in the walk
    /// over blocks would ever emit them. In id order, which is a valid order
    /// because a leaf that reads another (a `$simparam` fallback) was created
    /// after it.
    fn leaves(&mut self) -> Result<(), EmitError> {
        let mut defined: HashSet<ValueId> = HashSet::new();
        for block in &self.function.blocks {
            defined.extend(block.params.iter().copied());
            defined.extend(block.instructions.iter().map(|entry| entry.result));
        }
        let mut bindings = BindingLine::default();
        for value in &self.function.values {
            if !self.emitted[usize::from(value.id)] {
                continue;
            }
            if defined.contains(&value.id) {
                continue;
            }
            let expression = self.expression(value.id)?;
            let expression_is_atomic = self.inlined_expression_is_atomic(value.id);
            if let Some(slot) = self.inlined.get_mut(&value.id) {
                *slot = if expression_is_atomic {
                    expression
                } else {
                    format!("({expression})")
                };
                continue;
            }
            let binding = format!("let {}={expression};", self.value_name(value.id));
            bindings.write(&mut self.source, &binding);
        }
        Ok(())
    }

    /// Emit `block` and everything it flows into, stopping before `stop`.
    ///
    /// The arms of a diamond and the body of a loop are walked from a stack
    /// of pending steps rather than by recursion: a right-nested `?:` chain
    /// lowers to one diamond inside the else arm of the last, as deep as the
    /// chain is long, and the emitted text is the same either way.
    fn block(
        &mut self,
        block: BlockId,
        stop: Option<BlockId>,
        depth: usize,
    ) -> Result<(), EmitError> {
        let mut pending = vec![Pending::Region { block, stop, depth }];
        while let Some(step) = pending.pop() {
            match step {
                Pending::Region { block, stop, depth } => {
                    self.region(block, stop, depth, &mut pending)?
                }
                Pending::Arguments {
                    target,
                    args,
                    depth,
                } => self.pass_arguments(target, &args, depth),
                Pending::Line { depth, text } => self.line(depth, &text),
                Pending::EndDiamond {
                    start,
                    covered,
                    join,
                } => {
                    self.line(0, "}");
                    let end = self.source.len();
                    if let Some(outlines) = &mut self.outlines
                        && end - start - (outlines.covered - covered) >= Outlines::MIN_BYTES
                    {
                        let mut names = String::new();
                        for &param in &self.function.block(join).params {
                            if self.emitted[usize::from(param)] {
                                let _ = write!(names, "{},", self.names[usize::from(param)]);
                            }
                        }
                        outlines.edits.push((start, Boundary::Enter(names.clone())));
                        outlines.edits.push((end, Boundary::Leave(names)));
                        outlines.covered = covered + end - start;
                    }
                }
                Pending::Link { block, depth } => {
                    self.instructions(block, depth)?;
                    self.declare_loop_targets(block, depth);
                    self.open_link(block, depth)?;
                }
            }
        }
        Ok(())
    }

    /// Emit the straight-line run from `block` until it ends, reaches `stop`,
    /// or opens a construct whose arms or body are not inline; such a
    /// construct's steps, then the region after it, go on `pending`.
    fn region(
        &mut self,
        block: BlockId,
        stop: Option<BlockId>,
        depth: usize,
        pending: &mut Vec<Pending>,
    ) -> Result<(), EmitError> {
        let mut current = block;
        loop {
            if Some(current) == stop {
                return Ok(());
            }
            if self.loop_headers.contains(&current) {
                if !self.emitted_loops.insert(current) {
                    return Err(EmitError::UnstructuredControlFlow(current));
                }
                let (test, exit) = self.loop_test(current)?;
                pending.push(Pending::Region {
                    block: exit,
                    stop,
                    depth,
                });
                let steps = self.emit_loop(current, test, exit, depth)?;
                pending.extend(steps.into_iter().rev());
                return Ok(());
            }

            self.instructions(current, depth)?;
            match &self.function.block(current).terminator {
                CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {
                    return Ok(());
                }
                CfgTerminator::Jump { target, args } => {
                    let (target, args) = (*target, args.clone());
                    if self.loop_headers.contains(&target) {
                        self.initialize_or_pass_loop_arguments(target, &args, depth);
                    } else {
                        self.pass_arguments(target, &args, depth);
                    }
                    current = target;
                }
                CfgTerminator::Branch { .. } => {
                    // A conditional edge cannot initialize a carried value in
                    // both arms with one Rust declaration. Keep those loop
                    // targets declared outside the arms; each selected edge
                    // assigns them through the ordinary parallel-copy path.
                    self.declare_loop_targets(current, depth);
                    if let Some(chain) = self.else_chain(current) {
                        let (join, steps) = self.emit_else_chain(chain, depth)?;
                        pending.push(Pending::Region {
                            block: join,
                            stop,
                            depth,
                        });
                        pending.extend(steps.into_iter().rev());
                        return Ok(());
                    }
                    let (join, steps) = self.emit_diamond(current, depth)?;
                    if steps.is_empty() {
                        match join {
                            Some(join) => current = join,
                            None => return Ok(()),
                        }
                    } else {
                        if let Some(join) = join {
                            pending.push(Pending::Region {
                                block: join,
                                stop,
                                depth,
                            });
                        }
                        pending.extend(steps.into_iter().rev());
                        return Ok(());
                    }
                }
            }
        }
    }

    /// `if c { .. } else { .. }`, returning the block both arms reach and
    /// the steps, in order, that emit the arms after the opening line.
    fn emit_diamond(
        &mut self,
        block: BlockId,
        depth: usize,
    ) -> Result<(Option<BlockId>, Vec<Pending>), EmitError> {
        let CfgTerminator::Branch {
            condition,
            then_target,
            then_args,
            else_target,
            else_args,
        } = self.function.block(block).terminator.clone()
        else {
            return Err(EmitError::UnstructuredControlFlow(block));
        };

        let join = self.join_of(block);
        if let Some(join) = join
            && self.emit_single_value_diamond(
                condition,
                then_target,
                &then_args,
                else_target,
                &else_args,
                join,
                depth,
            )?
        {
            return Ok((Some(join), Vec::new()));
        }
        // Declared before the arms so both may assign it, which is also how
        // Rust's definite-assignment check ends up doing the SSA verification.
        let mut close = Pending::Line {
            depth,
            text: "}".into(),
        };
        if let Some(join) = join {
            let params = &self.function.block(join).params;
            // A shared join can be declared by an enclosing branch, and
            // loop-carried values must keep their enclosing mutable bindings.
            if let Some(outlines) = &self.outlines
                && !self.loop_headers.contains(&join)
                && params.len() <= 128
                && params.iter().any(|p| self.emitted[usize::from(*p)])
                && !params.iter().any(|p| self.declared.contains(p))
            {
                close = Pending::EndDiamond {
                    start: self.source.len(),
                    covered: outlines.covered,
                    join,
                };
            }
            self.declare_all(&params.clone(), depth);
        }

        let arm = |block, stop| Pending::Region {
            block,
            stop,
            depth: depth + 1,
        };
        if let Some(join) = join {
            let then_empty = self.empty_diamond_arm(then_target, &then_args, join);
            let else_empty = self.empty_diamond_arm(else_target, &else_args, join);
            if then_empty && else_empty {
                return Ok((Some(join), Vec::new()));
            }
            if else_empty {
                let condition = self.truth_operand(condition);
                self.line(depth, &format!("if {condition}{{"));
                self.pass_arguments(then_target, &then_args, depth + 1);
                return Ok((Some(join), vec![arm(then_target, Some(join)), close]));
            }
            if then_empty {
                let condition = self.false_operand(condition);
                self.line(depth, &format!("if {condition}{{"));
                self.pass_arguments(else_target, &else_args, depth + 1);
                return Ok((Some(join), vec![arm(else_target, Some(join)), close]));
            }
        }

        let condition = self.truth_operand(condition);
        self.line(depth, &format!("if {condition}{{"));
        self.pass_arguments(then_target, &then_args, depth + 1);
        Ok((
            join,
            vec![
                arm(then_target, join),
                Pending::Line {
                    depth,
                    text: "}else{".into(),
                },
                Pending::Arguments {
                    target: else_target,
                    args: else_args,
                    depth: depth + 1,
                },
                arm(else_target, join),
                close,
            ],
        ))
    }

    /// The else chain the branch at `head` starts, when it has at least
    /// [`FLAT_ELSE_CHAIN_LINKS`] links.
    ///
    /// A link is a diamond that is the whole else arm of the one before: a
    /// block of its own, entered only from that branch, that computes the next
    /// condition and branches on it. Its join is the one before's join, or
    /// does nothing but hand its parameters on to it unchanged, so each can
    /// share the binding of the parameter it is handed to.
    fn else_chain(&mut self, head: BlockId) -> Option<ElseChain> {
        if self.function.blocks.len() < FLAT_ELSE_CHAIN_LINKS
            || self.short_else_heads.contains(&head)
        {
            return None;
        }
        let join = self.join_of(head)?;
        if self.loop_headers.contains(&join) || !self.effectful_branches.contains(&head) {
            return None;
        }
        let mut links = vec![(head, join)];
        let mut renames = Vec::new();
        let (mut block, mut block_join) = (head, join);
        while let CfgTerminator::Branch {
            else_target,
            else_args,
            ..
        } = &self.function.block(block).terminator
        {
            let next = *else_target;
            if next == block_join
                || !else_args.is_empty()
                || self.loop_headers.contains(&next)
                || self.predecessor_counts[usize::from(next)] != 1
                || !self.function.block(next).params.is_empty()
                || !self.effectful_branches.contains(&next)
                || !matches!(
                    self.function.block(next).terminator,
                    CfgTerminator::Branch { .. }
                )
            {
                break;
            }
            let Some(next_join) = self.join_of(next) else {
                break;
            };
            if next_join != block_join {
                let Some(forwarded) = self.forwarded_parameters(next_join, block_join) else {
                    break;
                };
                renames.extend(forwarded);
            }
            links.push((next, next_join));
            (block, block_join) = (next, next_join);
        }
        if links.len() < FLAT_ELSE_CHAIN_LINKS {
            // Each link after the head has just one predecessor. Its
            // suffix cannot grow when emitted inside that predecessor.
            self.short_else_heads
                .extend(links.into_iter().skip(1).map(|(block, _)| block));
            return None;
        }
        Some(ElseChain { links, renames })
    }

    /// `inner`'s live parameters, each paired with the parameter of `outer` it
    /// is handed to, when `inner` does nothing else before jumping to `outer`.
    fn forwarded_parameters(
        &self,
        inner: BlockId,
        outer: BlockId,
    ) -> Option<Vec<(ValueId, ValueId)>> {
        let block = self.function.block(inner);
        if self.loop_headers.contains(&inner)
            || block
                .instructions
                .iter()
                .any(|instruction| self.emitted[usize::from(instruction.result)])
        {
            return None;
        }
        let CfgTerminator::Jump { target, args } = &block.terminator else {
            return None;
        };
        if *target != outer {
            return None;
        }
        let live = || {
            block
                .params
                .iter()
                .copied()
                .filter(|&p| self.emitted[usize::from(p)])
        };
        let mut remaining =
            (block.params.len() > 16).then(|| live().collect::<rustc_hash::FxHashSet<_>>());
        let mut pairs = Vec::new();
        for (parameter, argument) in self.function.block(outer).params.iter().zip(args) {
            if !self.emitted[usize::from(*parameter)] {
                continue;
            }
            let forwarded = match &mut remaining {
                Some(set) => set.remove(argument),
                None => block.params.contains(argument),
            };
            if !forwarded
                || self.wanted.contains(argument)
                || self.function.value(*argument).value_type
                    != self.function.value(*parameter).value_type
            {
                return None;
            }
            pairs.push((*argument, *parameter));
        }
        // A parameter handed to two outer ones cannot share both bindings.
        let each_once = match remaining {
            Some(set) => set.is_empty(),
            None => live().all(|p| pairs.iter().filter(|&&(inner, _)| inner == p).count() == 1),
        };
        each_once.then_some(pairs)
    }

    /// An else chain as one labeled block, `'c:{if c0{..;break 'c;} .. }`.
    ///
    /// Each link's then arm breaks out of the block once it has run, and a
    /// link whose condition is false falls through to the next, so the block
    /// is as deep as one link however many there are. Every inner join's
    /// parameters share the outermost join's bindings, which is what lets a
    /// then arm assign the chain's result directly. Returns the outermost join
    /// and the steps, in order, that emit the rest of the block.
    fn emit_else_chain(
        &mut self,
        chain: ElseChain,
        depth: usize,
    ) -> Result<(BlockId, Vec<Pending>), EmitError> {
        for (inner, outer) in chain.renames {
            self.names[usize::from(inner)] = self.value_name(outer).to_owned();
            self.declared.insert(inner);
        }
        let (head, join) = chain.links[0];
        self.declare_all(&self.function.block(join).params.clone(), depth);
        let label = format!("'c{}", usize::from(head));
        self.line(depth, &format!("{label}:{{"));
        self.open_link(head, depth + 1)?;
        let mut steps = Vec::with_capacity(3 * chain.links.len() + 3);
        let mut last = (head, join);
        for (index, (block, link_join)) in chain.links.into_iter().enumerate() {
            if index > 0 {
                steps.push(Pending::Link {
                    block,
                    depth: depth + 1,
                });
            }
            let (then_target, _) = self.branch_targets(block)?;
            steps.push(Pending::Region {
                block: then_target,
                stop: Some(link_join),
                depth: depth + 2,
            });
            steps.push(Pending::Line {
                depth: depth + 1,
                text: format!("break {label};}}"),
            });
            last = (block, link_join);
        }
        let (_, (else_target, else_args)) = self.branch_targets(last.0)?;
        steps.push(Pending::Arguments {
            target: else_target,
            args: else_args,
            depth: depth + 1,
        });
        steps.push(Pending::Region {
            block: else_target,
            stop: Some(last.1),
            depth: depth + 1,
        });
        steps.push(Pending::Line {
            depth,
            text: "}".into(),
        });
        Ok((join, steps))
    }

    /// `if c{` for one link of a flat else chain, and its then edge.
    fn open_link(&mut self, block: BlockId, depth: usize) -> Result<(), EmitError> {
        let CfgTerminator::Branch {
            condition,
            then_target,
            then_args,
            ..
        } = self.function.block(block).terminator.clone()
        else {
            return Err(EmitError::UnstructuredControlFlow(block));
        };
        let condition = self.truth_operand(condition);
        self.line(depth, &format!("if {condition}{{"));
        self.pass_arguments(then_target, &then_args, depth + 1);
        Ok(())
    }

    /// A branch's then target, and its else target with that edge's arguments.
    fn branch_targets(
        &self,
        block: BlockId,
    ) -> Result<(BlockId, (BlockId, Vec<ValueId>)), EmitError> {
        match &self.function.block(block).terminator {
            CfgTerminator::Branch {
                then_target,
                else_target,
                else_args,
                ..
            } => Ok((*then_target, (*else_target, else_args.clone()))),
            _ => Err(EmitError::UnstructuredControlFlow(block)),
        }
    }

    /// Whether emitting one arm would produce no live statements or edge writes.
    ///
    /// Shared preprocessing can remove every data value from a deeply nested
    /// region while canonical CFG DCE conservatively retains its conditions.
    /// Walk the whole arm so a chain of routing blocks and no-op diamonds is as
    /// empty as a direct edge to the join.
    fn empty_diamond_arm(&self, target: BlockId, edge_args: &[ValueId], join: BlockId) -> bool {
        !self.region_has_live_effect(target, edge_args, join)
    }

    /// Emit a one-value, straight-line diamond as one typed `if` expression.
    ///
    /// Multi-value joins deliberately retain ordinary edge assignments. Tuple
    /// expressions save source, but paired seven-sample BSIM-BULK measurements
    /// showed a repeatable 0.78% leaf-compile regression. Each non-empty arm
    /// must be a unique-predecessor block that jumps directly to the join, so
    /// this preserves instruction order and never moves work across a condition
    /// or loop boundary.
    #[allow(clippy::too_many_arguments)]
    fn emit_single_value_diamond(
        &mut self,
        condition: ValueId,
        then_target: BlockId,
        then_args: &[ValueId],
        else_target: BlockId,
        else_args: &[ValueId],
        join: BlockId,
        depth: usize,
    ) -> Result<bool, EmitError> {
        let params = self.function.block(join).params.clone();
        if params.len() != 1
            || !self.emitted[usize::from(params[0])]
            || self.declared.contains(&params[0])
        {
            return Ok(false);
        }
        let Some((then_block, then_result)) = self.single_value_arm(then_target, then_args, join)
        else {
            return Ok(false);
        };
        let Some((else_block, else_result)) = self.single_value_arm(else_target, else_args, join)
        else {
            return Ok(false);
        };

        let param = params[0];
        self.declared.insert(param);
        let condition = self.truth_operand(condition);
        self.line(
            depth,
            &format!("let {}=if {condition}{{", self.value_name(param)),
        );
        self.emit_single_value_arm(then_block, then_result, param, depth + 1)?;
        self.line(depth, "}else{");
        self.emit_single_value_arm(else_block, else_result, param, depth + 1)?;
        self.line(depth, "};");
        Ok(true)
    }

    /// Return the optional straight-line arm block and its one join argument.
    fn single_value_arm(
        &self,
        target: BlockId,
        edge_args: &[ValueId],
        join: BlockId,
    ) -> Option<(Option<BlockId>, ValueId)> {
        if target == join {
            return (edge_args.len() == 1).then(|| (None, edge_args[0]));
        }
        let block = self.function.block(target);
        if self.loop_headers.contains(&target)
            || self.predecessor_counts[usize::from(target)] != 1
            || !block.params.is_empty()
            || !edge_args.is_empty()
        {
            return None;
        }
        let CfgTerminator::Jump { target, args } = &block.terminator else {
            return None;
        };
        (*target == join && args.len() == 1).then(|| (Some(block.id), args[0]))
    }

    fn emit_single_value_arm(
        &mut self,
        block: Option<BlockId>,
        result: ValueId,
        target: ValueId,
        depth: usize,
    ) -> Result<(), EmitError> {
        if let Some(block) = block {
            self.instructions(block, depth)?;
        }
        let result = self.coerce_operand(result, self.function.value(target).value_type);
        self.line(depth, &result);
        Ok(())
    }

    /// `loop { .. if !c { break } .. }` for the header/body/exit triple the
    /// lowering builds.
    /// Returns the steps, in order, that emit the body and close the loop.
    fn emit_loop(
        &mut self,
        header: BlockId,
        test: BlockId,
        exit: BlockId,
        depth: usize,
    ) -> Result<Vec<Pending>, EmitError> {
        // The carried variables enter with the values the edge into the loop
        // supplied, and are reassigned on the back edge.
        for param in &self.function.block(header).params.clone() {
            self.declare_mutable(*param, depth);
        }
        // The header executes even when the first test exits the loop. Its
        // values therefore dominate the exit in SSA, but a Rust `let` inside
        // `loop` would hide them from downstream users. Retain their bindings
        // outside the lexical loop and refresh them on every header visit.
        for instruction in &self.function.block(header).instructions.clone() {
            let value = instruction.result;
            if self.loop_header_exports.contains(&value) && self.declared.insert(value) {
                // Every exit passes through this header's assignment, so a
                // synthetic zero initialization is unnecessary.
                self.line(depth, &format!("let mut {};", self.value_name(value)));
            }
        }
        if self.bindings.loop_abort_exit.is_some() {
            self.line(depth, "let mut loop_trips=0usize;");
        }
        self.line(depth, "loop{");
        // The condition can itself contain diamonds (a ternary or a
        // guarded logical operand). Emit them inside the loop, up to the
        // branch that actually chooses between the body and the exit.
        if test != header {
            self.loop_headers.remove(&header);
            self.block(header, Some(test), depth + 1)?;
            self.loop_headers.insert(header);
        }
        self.instructions(test, depth + 1)?;

        let CfgTerminator::Branch {
            condition,
            then_target,
            then_args,
            else_target,
            else_args,
        } = self.function.block(test).terminator.clone()
        else {
            return Err(EmitError::UnstructuredControlFlow(test));
        };
        let (body, body_args, exit_args, condition) = if exit == else_target {
            (
                then_target,
                then_args,
                else_args,
                self.false_operand(condition),
            )
        } else {
            (
                else_target,
                else_args,
                then_args,
                self.truth_operand(condition),
            )
        };

        self.line(depth + 1, &format!("if {condition}{{"));
        self.pass_arguments(exit, &exit_args, depth + 2);
        self.line(depth + 2, "break;");
        self.line(depth + 1, "}");

        // Count only taken iterations. Return from the whole evaluation so
        // a nested loop cannot restart and no partial stamps can escape.
        if let Some(exit) = self.bindings.loop_abort_exit {
            let (phase, result) = match exit {
                LoopAbortExit::Evaluation => ("analog", String::new()),
                LoopAbortExit::Preprocess(count) => ("preprocessing", format!(" [0.0;{count}]")),
                LoopAbortExit::Noise => ("noise", " ctx.check_noise_evaluation()".into()),
            };
            self.line(depth + 1, "loop_trips=loop_trips.wrapping_add(1);");
            let _ = write!(
                self.source,
                "if ctx.analog_loop_aborted(\"{phase}\",loop_trips){{return{result}"
            );
            if let Some(outlines) = &mut self.outlines {
                outlines.edits.push((self.source.len(), Boundary::Abort));
            }
            self.source.push_str(";}\n");
        }

        self.pass_arguments(body, &body_args, depth + 1);
        // Falling out of the body means reaching the back edge, whose arguments
        // were already assigned by `pass_arguments` on the jump.
        Ok(vec![
            Pending::Region {
                block: body,
                stop: Some(header),
                depth: depth + 1,
            },
            Pending::Line {
                depth,
                text: "}".into(),
            },
        ])
    }

    /// Follow joins of the expression computing the test. A branch is
    /// the loop decision only when one edge exits directly at the join
    /// and the other can return to the header without passing that join.
    /// This also distinguishes a one-sided conditional from a loop exit.
    fn loop_test(&self, header: BlockId) -> Result<(BlockId, BlockId), EmitError> {
        let mut current = header;
        let mut seen = HashSet::new();
        while seen.insert(current) {
            if current != header && self.loop_headers.contains(&current) {
                break;
            }
            match self.function.block(current).terminator {
                CfgTerminator::Jump { target, .. } => current = target,
                CfgTerminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    let Some(join) = self.join_of(current) else {
                        break;
                    };
                    if (else_target == join && self.reaches_back_to(then_target, header, join))
                        || (then_target == join && self.reaches_back_to(else_target, header, join))
                    {
                        return Ok((current, join));
                    }
                    current = join;
                }
                _ => break,
            }
        }
        Err(EmitError::UnstructuredControlFlow(header))
    }

    /// Whether `candidate` leads back to `header` without passing `other`.
    fn reaches_back_to(&self, candidate: BlockId, header: BlockId, other: BlockId) -> bool {
        let mut seen: HashSet<BlockId> = HashSet::new();
        let mut stack = vec![candidate];
        while let Some(block) = stack.pop() {
            if block == header {
                return true;
            }
            if block == other || !seen.insert(block) {
                continue;
            }
            stack.extend(self.function.block(block).successors());
        }
        false
    }

    /// The block both arms of a branch reconverge at.
    ///
    /// It is the branching block's immediate post-dominator, computed once for
    /// the whole function. Searching for it per branch instead — walking
    /// forward from each arm until the frontiers meet — is quadratic in the
    /// block count, which on a CMC-class model with a few thousand blocks
    /// dominated emission time.
    fn join_of(&self, block: BlockId) -> Option<BlockId> {
        match self.post_dominators[usize::from(block)] {
            Some(join) if join != block => Some(join),
            _ => None,
        }
    }

    fn instructions(&mut self, block: BlockId, depth: usize) -> Result<(), EmitError> {
        // A parameter is assigned by the edge that arrived here, so its value is
        // already the one this block sees.
        for param in &self.function.block(block).params.clone() {
            if !self.emitted[usize::from(*param)] {
                continue;
            }
            self.capture(*param, depth);
        }
        let mut bindings = BindingLine::default();
        for instruction in &self.function.block(block).instructions.clone() {
            if !self.emitted[usize::from(instruction.result)] {
                continue;
            }
            let expression = self.expression(instruction.result)?;
            if self.function.value(instruction.result).value_type == CfgValueType::AnalogEffect {
                self.line(depth, &format!("{expression};"));
                continue;
            }
            // Composite expressions are parenthesised because they are about to
            // be dropped into the middle of another expression. Constructor,
            // call, literal, and indexing forms are already atomic, so wrapping
            // those only adds tokens for rustc to parse.
            let expression_is_atomic = self.inlined_expression_is_atomic(instruction.result);
            if let Some(slot) = self.inlined.get_mut(&instruction.result) {
                *slot = if expression_is_atomic {
                    expression
                } else {
                    format!("({expression})")
                };
                continue;
            }
            let name = self.value_name(instruction.result);
            if self.declared.contains(&instruction.result) {
                self.line(depth, &format!("{name}={expression};"));
            } else {
                let binding = format!("let {name}={expression};");
                bindings.write(&mut self.source, &binding);
            }
            self.capture(instruction.result, depth);
        }
        Ok(())
    }

    /// Copy a wanted value out of the region that defines it.
    ///
    /// `depth` is the lexical nesting of the statement being emitted: one is the
    /// body's own level, where a binding outlives the walk and needs no copy.
    /// Anything deeper is inside an `if` arm or a `loop`, and the copy is the
    /// only way its value reaches the caller. Inside a loop the assignment runs
    /// every iteration and what survives is the last one, which is what "the
    /// value after the loop" means.
    fn capture(&mut self, value: ValueId, depth: usize) {
        if self.function.value(value).value_type == CfgValueType::AnalogEffect {
            return;
        }
        if depth <= 1 || !self.wanted.contains(&value) || self.captured.contains_key(&value) {
            return;
        }
        let name = format!("o{}", self.value_name(value));
        self.line(depth, &format!("{name}={};", self.value_name(value)));
        self.captured.insert(value, name);
    }

    fn capture_declarations(&self) -> String {
        let mut out = String::new();
        for (value, name) in &self.captured {
            let initial = self.zero(*value);
            let _ = writeln!(out, "let mut {name}={initial};");
        }
        out
    }

    fn output_name(&self, value: ValueId) -> String {
        self.captured
            .get(&value)
            .cloned()
            .unwrap_or_else(|| self.value_name(value).to_owned())
    }

    fn live_edge_copies(&self, target: BlockId, args: &[ValueId]) -> Vec<(ValueId, ValueId)> {
        self.function
            .block(target)
            .params
            .iter()
            .copied()
            .zip(args.iter().copied())
            .filter(|(parameter, _)| self.emitted[usize::from(*parameter)])
            .collect()
    }

    /// Assign a successor's parameters from the arguments on this edge.
    ///
    /// Through temporaries only when an argument is itself one of the
    /// parameters being written — a loop that swaps two carried variables would
    /// otherwise feed the first assignment into the second read. A merge at the
    /// end of a conditional never has that shape, and on a model with a few
    /// thousand blocks the temporaries are otherwise two emitted lines per
    /// parameter per edge for nothing.
    fn pass_arguments(&mut self, target: BlockId, args: &[ValueId], depth: usize) {
        let pairs = self.live_edge_copies(target, args);
        self.emit_edge_copies(pairs, depth);
    }

    fn emit_edge_copies(&mut self, pairs: Vec<(ValueId, ValueId)>, depth: usize) {
        if pairs.is_empty() {
            return;
        }
        if !edge_copies_overlap(&pairs) {
            // A branch can pass thousands of these independent, short
            // copies. Keep their order and token boundaries while sharing
            // each line's indentation, without emitting unbounded lines.
            let mut line = String::new();
            for group in pairs.chunks(8) {
                for &(param, argument) in group {
                    let argument =
                        self.coerce_operand(argument, self.function.value(param).value_type);
                    if !line.is_empty()
                        && line.len() + self.value_name(param).len() + argument.len() + 2 > 96
                    {
                        self.line(depth, &line);
                        line.clear();
                    }
                    let _ = write!(line, "{}={argument};", self.value_name(param));
                }
                self.line(depth, &line);
                line.clear();
            }
            return;
        }
        for (index, (param, argument)) in pairs.iter().copied().enumerate() {
            let argument = self.coerce_operand(argument, self.function.value(param).value_type);
            self.line(depth, &format!("let edge{index}={argument};"));
        }
        for (index, (param, _)) in pairs.into_iter().enumerate() {
            self.line(depth, &format!("{} = edge{index};", self.value_name(param)));
        }
    }

    /// Initialize loop-carried values directly on their first unconditional
    /// edge, then use ordinary parallel assignments on every later edge.
    ///
    /// The old path emitted `let mut value = 0.0; value = argument;` for every
    /// loop parameter even when a unique preheader supplied its real initial
    /// value immediately. Direct initialization is valid only when every live
    /// parameter is new and no argument refers to a parameter being declared.
    /// Conditional entries, back edges, and swaps retain `pass_arguments`.
    fn initialize_or_pass_loop_arguments(
        &mut self,
        target: BlockId,
        args: &[ValueId],
        depth: usize,
    ) {
        let pairs = self.live_edge_copies(target, args);
        if pairs.is_empty() {
            return;
        }
        let can_initialize = pairs
            .iter()
            .all(|(parameter, _)| !self.declared.contains(parameter))
            && !edge_copies_overlap(&pairs);
        if !can_initialize {
            for (parameter, _) in &pairs {
                self.declare_mutable(*parameter, depth);
            }
            self.emit_edge_copies(pairs, depth);
            return;
        }
        for (parameter, argument) in pairs {
            self.declared.insert(parameter);
            let argument = self.coerce_operand(argument, self.function.value(parameter).value_type);
            self.line(
                depth,
                &format!("let mut {}={argument};", self.value_name(parameter)),
            );
        }
    }

    fn declare_loop_targets(&mut self, block: BlockId, depth: usize) {
        for successor in self.function.block(block).successors() {
            if !self.loop_headers.contains(&successor) {
                continue;
            }
            for param in &self.function.block(successor).params.clone() {
                self.declare_mutable(*param, depth);
            }
        }
    }

    fn declare_all(&mut self, values: &[ValueId], depth: usize) {
        for value in values {
            if !self.emitted[usize::from(*value)] {
                continue;
            }
            if self.declared.insert(*value) {
                self.line(depth, &format!("let {};", self.value_name(*value)));
            }
        }
    }

    fn declare_mutable(&mut self, value: ValueId, depth: usize) {
        if !self.emitted[usize::from(value)] {
            return;
        }
        if self.declared.insert(value) {
            let initial = self.zero(value);
            self.line(
                depth,
                &format!("let mut {}={initial};", self.value_name(value)),
            );
        }
    }

    fn zero(&self, value: ValueId) -> String {
        if self.function.value(value).value_type == CfgValueType::AnalogEffect {
            return "()".into();
        }
        if self.function.value(value).value_type == CfgValueType::Boolean {
            return "false".to_string();
        }
        match self.function.lanes_of(value) {
            Some(lanes) if lanes.len() > 1 => {
                format!("{}([0.0;{}])", lane_type_name(lanes.len()), lanes.len())
            }
            Some(_) | None => "0.0".to_string(),
        }
    }

    fn line(&mut self, _depth: usize, text: &str) {
        self.source.push_str(text);
        self.source.push('\n');
    }

    /// How a reader names `value`: its binding, or its whole expression when it
    /// was chosen for substitution.
    fn operand(&self, value: ValueId) -> String {
        if self.function.value(value).value_type == CfgValueType::AnalogEffect {
            return "()".into();
        }
        match self.inlined.get(&value) {
            Some(expression) if !expression.is_empty() => expression.clone(),
            _ => self.value_name(value).to_owned(),
        }
    }

    /// A value in numeric context, preserving Verilog-A's `0.0`/`1.0`
    /// representation only at the boundary where arithmetic requires it.
    fn numeric_operand(&self, value: ValueId) -> String {
        let operand = self.operand(value);
        if self.function.value(value).value_type == CfgValueType::Boolean {
            format!("({operand} as u8 as f64)")
        } else {
            operand
        }
    }

    /// A value in control-flow context. IEEE NaN remains true because the
    /// numeric rule is exactly `value != 0.0`, matching the evaluator.
    fn truth_operand(&self, value: ValueId) -> String {
        if let CfgValueKind::ParameterGiven(parameter) = self.function.value(value).kind {
            return format!(
                "{}[{}]",
                self.bindings.parameter_given,
                usize::from(parameter)
            );
        }
        let operand = self.operand(value);
        if self.function.value(value).value_type == CfgValueType::Boolean {
            operand
        } else {
            format!("{operand}!=0.0")
        }
    }

    fn false_operand(&self, value: ValueId) -> String {
        if let CfgValueKind::ParameterGiven(parameter) = self.function.value(value).kind {
            return format!(
                "!{}[{}]",
                self.bindings.parameter_given,
                usize::from(parameter)
            );
        }
        let operand = self.operand(value);
        if self.function.value(value).value_type == CfgValueType::Boolean {
            format!("!{operand}")
        } else {
            format!("{operand}==0.0")
        }
    }

    /// Coerce an edge or output to the representation its destination expects.
    fn coerce_operand(&self, value: ValueId, target: CfgValueType) -> String {
        match target {
            CfgValueType::AnalogEffect => self.operand(value),
            CfgValueType::Boolean => self.truth_operand(value),
            CfgValueType::Real
                if self.function.value(value).value_type == CfgValueType::Boolean =>
            {
                self.numeric_operand(value)
            }
            CfgValueType::Real | CfgValueType::Lanes(_) => self.operand(value),
            // No coercion exists. This emitter produces `f64` arithmetic, and
            // a four-state value has no `f64` that means the same thing;
            // `ModelPlan::build` refuses a module carrying one before any of
            // it is emitted, so reaching here is a routing bug.
            CfgValueType::Integer | CfgValueType::FourState { .. } | CfgValueType::Effect => {
                self.operand(value)
            }
        }
    }

    fn inlined_expression_is_atomic(&self, value: ValueId) -> bool {
        if let CfgValueKind::RealConstant(literal) = self.function.value(value).kind {
            // In Rust the sign is a unary operator. A method call binds
            // tighter than that operator, including for negative zero.
            return !literal.is_sign_negative();
        }
        if matches!(
            self.function.value(value).kind,
            CfgValueKind::ParameterGiven(_)
        ) && self.function.value(value).value_type != CfgValueType::Boolean
        {
            return false;
        }
        if matches!(self.function.value(value).kind, CfgValueKind::Staged { .. })
            && self.function.value(value).value_type == CfgValueType::Boolean
        {
            return false;
        }
        if let CfgValueKind::Outer(index) = self.function.value(value).kind {
            return self.bindings.outer[index as usize]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '[' | ']'));
        }
        matches!(
            self.function.value(value).kind,
            CfgValueKind::Unary {
                op: CfgUnaryOp::Sqrt
                    | CfgUnaryOp::Abs
                    | CfgUnaryOp::Exp
                    | CfgUnaryOp::Ln
                    | CfgUnaryOp::Floor
                    | CfgUnaryOp::Ceil,
                ..
            } | CfgValueKind::Binary {
                op: CfgBinaryOp::Pow | CfgBinaryOp::Hypot | CfgBinaryOp::Atan2,
                ..
            } | CfgValueKind::BooleanConstant(_)
                | CfgValueKind::Parameter(_)
                | CfgValueKind::ParameterGiven(_)
                | CfgValueKind::EventState(_)
                | CfgValueKind::EvaluationInput(_)
                | CfgValueKind::Temperature
                | CfgValueKind::ThermalVoltage
                | CfgValueKind::ThermalVoltagePerKelvin
                | CfgValueKind::Multiplicity
                | CfgValueKind::Time
                | CfgValueKind::NodePotential(_)
                | CfgValueKind::BranchFlow(_)
                | CfgValueKind::BranchUnknownFlow(_)
                | CfgValueKind::Staged { .. }
                | CfgValueKind::Outer(_)
                | CfgValueKind::Ddt { .. }
                | CfgValueKind::DdtDerivative { .. }
                | CfgValueKind::Idt { .. }
                | CfgValueKind::IdtScale
                | CfgValueKind::PeriodicSiteOutput { .. }
                | CfgValueKind::Limit { .. }
                | CfgValueKind::LimitPrevious { .. }
                | CfgValueKind::LaneSplat(_)
                | CfgValueKind::LaneWiden { .. }
                | CfgValueKind::LaneExtract { .. }
                | CfgValueKind::SumProductsDiv { .. }
                | CfgValueKind::LaneSumProductsDiv { .. }
        )
    }

    fn is_inlineable_leaf(kind: &CfgValueKind) -> bool {
        matches!(
            kind,
            CfgValueKind::RealConstant(_)
                | CfgValueKind::BooleanConstant(_)
                | CfgValueKind::Parameter(_)
                | CfgValueKind::ParameterGiven(_)
                | CfgValueKind::EventState(_)
                | CfgValueKind::EvaluationInput(_)
                | CfgValueKind::Temperature
                | CfgValueKind::ThermalVoltage
                | CfgValueKind::ThermalVoltagePerKelvin
                | CfgValueKind::Multiplicity
                | CfgValueKind::Time
                | CfgValueKind::NodePotential(_)
                | CfgValueKind::BranchFlow(_)
                | CfgValueKind::BranchUnknownFlow(_)
                | CfgValueKind::Staged { .. }
                | CfgValueKind::Outer(_)
        )
    }

    /// Exact emitted length of an immutable constant leaf, when it has one.
    fn constant_leaf_expression_len(&self, value: ValueId) -> Option<usize> {
        match self.function.value(value).kind {
            CfgValueKind::RealConstant(constant) => Some(real_literal(constant).len()),
            CfgValueKind::BooleanConstant(constant) => Some(if constant {
                "true".len()
            } else {
                "false".len()
            }),
            CfgValueKind::LaneSplat(constant) => {
                let width = self.function.lanes_of(value).map_or(0, <[u32]>::len);
                let literal = real_literal(constant);
                Some(if width == 1 {
                    literal.len()
                } else {
                    format!("{}([{literal};{width}])", lane_type_name(width)).len()
                })
            }
            _ => None,
        }
    }

    fn unary_expression(&self, op: CfgUnaryOp, input: ValueId) -> String {
        if op == CfgUnaryOp::Not {
            unary(op, &self.truth_operand(input))
        } else {
            unary(op, &self.numeric_operand(input))
        }
    }

    fn binary_expression(&self, op: CfgBinaryOp, left: ValueId, right: ValueId) -> String {
        if matches!(op, CfgBinaryOp::And | CfgBinaryOp::Or) {
            binary(op, &self.truth_operand(left), &self.truth_operand(right))
        } else {
            binary(
                op,
                &self.numeric_operand(left),
                &self.numeric_operand(right),
            )
        }
    }

    fn expression(&self, value: ValueId) -> Result<String, EmitError> {
        let bindings = self.bindings;
        Ok(match &self.function.value(value).kind {
            CfgValueKind::AnalogFileOpen { site, index } => format!(
                "analog_file_open({site}, {})",
                index
                    .map(|id| self.numeric_operand(id))
                    .unwrap_or_else(|| "0.0".to_owned())
            ),
            CfgValueKind::AnalogTasksEnabled | CfgValueKind::AnalogTaskGuard(_) => {
                return Err(EmitError::UnsupportedStatefulOperator {
                    value,
                    operator: "executable-only analog task dispatch",
                });
            }
            CfgValueKind::AnalogCounter { .. } => {
                return Err(EmitError::UnsupportedStatefulOperator {
                    value,
                    operator: "executable analog occurrence binding",
                });
            }
            // A generated model has no task table at run time, so it journals
            // the whole typed argument list, literals included.
            CfgValueKind::AnalogTask(task) if task.kind.records_operands() => {
                use crate::analog_tasks::AnalogTaskOperand;
                let arguments = task
                    .arguments
                    .iter()
                    .map(|argument| match argument {
                        AnalogTaskOperand::String(text) => format!(
                            "rspice_veriloga_runtime::AnalogTaskArgument::String(String::from({:?}))",
                            text.as_str()
                        ),
                        AnalogTaskOperand::StringIndex { index, values } => format!(
                            "rspice_veriloga_runtime::AnalogTaskArgument::String(match {} as i64 {{ \
                                -1 => format!(\"{{}}{{}}\", instance_name, {:?}), \
                                i => {:?}.get(i as usize).copied().unwrap_or_default().to_owned(), \
                            }})",
                            self.numeric_operand(*index),
                            task.instance.as_str(),
                            values
                        ),
                        AnalogTaskOperand::Integer(value) => format!(
                            "rspice_veriloga_runtime::AnalogTaskArgument::Integer(({}).round() as i64)",
                            self.numeric_operand(*value)
                        ),
                        AnalogTaskOperand::Real(value) => format!(
                            "rspice_veriloga_runtime::AnalogTaskArgument::Real({})",
                            self.numeric_operand(*value)
                        ),
                    })
                    .collect::<Vec<_>>();
                format!(
                    "analog_output({}, rspice_veriloga_runtime::AnalogTaskKind::{:?}, {}, Box::new([{}]))",
                    task.site,
                    task.kind,
                    bindings.time,
                    arguments.join(", ")
                )
            }
            CfgValueKind::AnalogTask(task) => {
                let operand =
                    task.finish_operand()
                        .ok_or(EmitError::UnsupportedStatefulOperator {
                            value,
                            operator: "analog task",
                        })?;
                format!(
                    "{}({}, {}, {})",
                    bindings.analog_finish,
                    task.site,
                    bindings.time,
                    self.numeric_operand(*operand)
                )
            }
            CfgValueKind::RealConstant(constant) => real_literal(*constant),
            CfgValueKind::BooleanConstant(constant) => {
                if *constant {
                    "true".into()
                } else {
                    "false".into()
                }
            }
            CfgValueKind::BlockParameter => self.value_name(value).to_owned(),
            CfgValueKind::Parameter(parameter) => {
                format!("{}[{}]", bindings.parameters, usize::from(*parameter))
            }
            CfgValueKind::ParameterGiven(parameter) => {
                let given = format!("{}[{}]", bindings.parameter_given, usize::from(*parameter));
                if self.function.value(value).value_type == CfgValueType::Boolean {
                    given
                } else {
                    format!("{given} as u8 as f64")
                }
            }
            CfgValueKind::PortConnected(port) => {
                let connected = format!("{}[{port}]", bindings.port_connected);
                if self.function.value(value).value_type == CfgValueType::Boolean {
                    connected
                } else {
                    format!("{connected} as u8 as f64")
                }
            }
            CfgValueKind::EventState(slot) | CfgValueKind::EvaluationInput(slot) => {
                format!("{}[{slot}]", bindings.event_state)
            }
            CfgValueKind::Temperature => bindings.temperature.clone(),
            CfgValueKind::ThermalVoltage => bindings.thermal_voltage.clone(),
            CfgValueKind::ThermalVoltagePerKelvin => bindings.thermal_voltage_per_kelvin.clone(),
            CfgValueKind::Multiplicity => bindings.multiplicity.clone(),
            CfgValueKind::Time => bindings.time.clone(),
            CfgValueKind::Analysis(name) => analysis_expression(&bindings.analysis, name),
            CfgValueKind::SimParamValue(parameter) => {
                format!("{}({:?})", bindings.simparam_required, parameter.name())
            }
            CfgValueKind::SimParamPresent(parameter) => {
                format!("{}({:?})", bindings.simparam_present, parameter.name())
            }
            CfgValueKind::NodePotential(node) => {
                format!("{}[{}]", bindings.node_potentials, usize::from(*node))
            }
            CfgValueKind::BranchFlow(branch) => {
                format!("{}[{}]", bindings.branch_flows, usize::from(*branch))
            }
            CfgValueKind::BranchUnknownFlow(unknown) => format!(
                "{}[{}]",
                bindings.branch_unknown_flows,
                usize::from(*unknown)
            ),
            CfgValueKind::NoiseProcess(_) => "0f64".into(),
            CfgValueKind::Ddt { operator, input } => {
                let slot = bindings
                    .ddt_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator));
                let input = self.numeric_operand(*input);
                match bindings.periodic_ddt.get(operator) {
                    Some(site) => format!(
                        "match ctx.periodic_frame() {{ Some(periodic_frame) => \
                         periodic_frame.primal({site}, {input}, 0.0), None => {}({slot}, {input}) }}",
                        bindings.ddt
                    ),
                    None => format!("{}({slot}, {input})", bindings.ddt),
                }
            }
            CfgValueKind::DdtDerivative {
                operator,
                primal,
                input_derivative,
            } => {
                let slot = bindings
                    .ddt_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator));
                let lanes = self.function.lanes_of(value);
                let width = lanes.map_or(1, <[u32]>::len);
                let periodic = bindings.periodic_ddt.get(operator);
                let recorded = bindings.charge_places.get(operator);
                let place = |lane: &u32| recorded.and_then(|places| places.get(lane)).copied();
                if width == 1 {
                    let primal = self.numeric_operand(*primal);
                    let input = self.lane_element(*input_derivative, 0);
                    let ordinary = match lanes.and_then(<[u32]>::first).and_then(place) {
                        Some(place) => {
                            format!("ddt_recorded_derivative({slot},{place},{primal},{input})")
                        }
                        None => format!("{}({slot},{primal},{input})", bindings.ddt_derivative),
                    };
                    match periodic {
                        Some(site) => format!(
                            "match ctx.periodic_frame() {{ Some(periodic_frame) => \
                             periodic_frame.derivative({site}, {input}, 0.0, {}u32), None => {ordinary} }}",
                            lanes.and_then(<[u32]>::first).copied().unwrap_or(u32::MAX)
                        ),
                        None => ordinary,
                    }
                } else {
                    let primal = self.numeric_operand(*primal);
                    let input = self.operand(*input_derivative);
                    let places: Option<Vec<String>> = lanes
                        .unwrap_or_default()
                        .iter()
                        .map(|lane| place(lane).map(|place| place.to_string()))
                        .collect();
                    let ordinary = match places {
                        Some(places) => format!(
                            "ddt_recorded_derivative({slot},[{}][i],{primal},({input})[i])",
                            places.join(", ")
                        ),
                        None => {
                            format!("{}({slot},{primal},({input})[i])", bindings.ddt_derivative)
                        }
                    };
                    let element = match periodic {
                        Some(site) => format!(
                            "match ctx.periodic_frame() {{ Some(periodic_frame) => \
                             periodic_frame.derivative({site}, ({input})[i], 0.0, [{}][i]), None => {ordinary} }}",
                            lanes
                                .unwrap_or_default()
                                .iter()
                                .map(|lane| format!("{lane}u32"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        None => ordinary,
                    };
                    format!(
                        "{}(std::array::from_fn(|i| {element}))",
                        lane_type_name(width)
                    )
                }
            }
            CfgValueKind::Idt {
                operator,
                input,
                ic,
            } => {
                let slot = bindings
                    .idt_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator));
                let input = self.numeric_operand(*input);
                let ic = self.numeric_operand(*ic);
                let ordinary = format!("{}({slot}, {input}, {ic})", bindings.idt);
                match bindings.periodic_idt.get(operator) {
                    Some(site) => format!(
                        "match ctx.periodic_frame() {{ Some(periodic_frame) => \
                         periodic_frame.primal({site}, {input}, {ic}), None => {ordinary} }}"
                    ),
                    None => ordinary,
                }
            }
            CfgValueKind::IdtScale => format!("{}()", bindings.idt_scale),
            CfgValueKind::IdtMod {
                operator,
                input,
                ic,
                modulus,
                offset,
            } => {
                let slot = bindings
                    .idtmod_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator));
                format!(
                    "{}(&mut {}[{slot}],{slot},{},{},{},{})",
                    bindings.idtmod,
                    bindings.idtmod_state,
                    self.numeric_operand(*input),
                    self.numeric_operand(*ic),
                    self.numeric_operand(*modulus),
                    self.numeric_operand(*offset)
                )
            }
            CfgValueKind::PeriodicSiteOutput {
                site,
                input,
                fallback,
            } => {
                let input = self.numeric_operand(*input);
                let fallback = self.numeric_operand(*fallback);
                format!(
                    "{}({input}, match ctx.periodic_frame() {{ Some(periodic_frame) => \
                     periodic_frame.primal({site}, {input}, {fallback}), None => {fallback} }})",
                    bindings.checked_value
                )
            }
            CfgValueKind::IdtModInitial {
                input,
                ic,
                modulus,
                offset,
            } => {
                format!(
                    "{}({},{},{},{})",
                    bindings.idtmod_initial,
                    self.numeric_operand(*input),
                    self.numeric_operand(*ic),
                    self.numeric_operand(*modulus),
                    self.numeric_operand(*offset)
                )
            }
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap: Some((modulus, offset, modulus_derivative)),
            } => {
                let slot = bindings
                    .idtmod_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator));
                let ic = match self.function.value(*primal).kind {
                    CfgValueKind::IdtMod { ic, .. } | CfgValueKind::IdtModInitial { ic, .. } => ic,
                    _ => {
                        return Err(EmitError::UnsupportedStatefulOperator {
                            value,
                            operator: "idtmod derivative without a direct primal",
                        });
                    }
                };
                let prefix = format!(
                    "{}(&{}[{slot}],{slot},{},{},{},{}",
                    bindings.idtmod_derivative,
                    bindings.idtmod_state,
                    self.numeric_operand(*primal),
                    self.numeric_operand(ic),
                    self.numeric_operand(*modulus),
                    self.numeric_operand(*offset)
                );
                let width = self.function.lanes_of(value).map_or(1, |lanes| lanes.len());
                if width == 1 {
                    format!(
                        "{prefix},[{},{},{}])",
                        self.lane_element(*input_derivative, 0),
                        self.lane_element(*ic_derivative, 0),
                        self.lane_element(*modulus_derivative, 0)
                    )
                } else {
                    format!(
                        "{}(std::array::from_fn(|i| {prefix},[({})[i],({})[i],({})[i]])))",
                        lane_type_name(width),
                        self.operand(*input_derivative),
                        self.operand(*ic_derivative),
                        self.operand(*modulus_derivative)
                    )
                }
            }
            CfgValueKind::IdtModBranchDerivative {
                primal,
                ic,
                modulus,
                offset,
                integral_derivative,
                modulus_derivative,
            } => {
                let prefix = format!(
                    "{}({},{},{},{}",
                    bindings.idtmod_branch_derivative,
                    self.numeric_operand(*primal),
                    self.numeric_operand(*ic),
                    self.numeric_operand(*modulus),
                    self.numeric_operand(*offset)
                );
                let width = self.function.lanes_of(value).map_or(1, |lanes| lanes.len());
                if width == 1 {
                    format!(
                        "{prefix},{},{})",
                        self.lane_element(*integral_derivative, 0),
                        self.lane_element(*modulus_derivative, 0)
                    )
                } else {
                    format!(
                        "{}(std::array::from_fn(|i| {prefix},({})[i],({})[i])))",
                        lane_type_name(width),
                        self.operand(*integral_derivative),
                        self.operand(*modulus_derivative)
                    )
                }
            }
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap: None,
            } => {
                let slot = bindings
                    .idt_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator));
                let lanes = self.function.lanes_of(value);
                let width = lanes.map_or(1, <[u32]>::len);
                let periodic = bindings.periodic_idt.get(operator);
                if width == 1 {
                    let input = self.lane_element(*input_derivative, 0);
                    let ic = self.lane_element(*ic_derivative, 0);
                    let ordinary = format!(
                        "{}({slot},{},{input},{ic})",
                        bindings.idt_derivative,
                        self.numeric_operand(*primal)
                    );
                    match periodic {
                        Some(site) => format!(
                            "match ctx.periodic_frame() {{ Some(periodic_frame) => \
                             periodic_frame.derivative({site}, {input}, {ic}, {}u32), None => {ordinary} }}",
                            lanes.and_then(<[u32]>::first).copied().unwrap_or(u32::MAX)
                        ),
                        None => ordinary,
                    }
                } else {
                    let input = self.operand(*input_derivative);
                    let ic = self.operand(*ic_derivative);
                    let ordinary = format!(
                        "{}({slot},{},({input})[i],({ic})[i])",
                        bindings.idt_derivative,
                        self.numeric_operand(*primal)
                    );
                    let element = match periodic {
                        Some(site) => format!(
                            "match ctx.periodic_frame() {{ Some(periodic_frame) => \
                             periodic_frame.derivative({site}, ({input})[i], ({ic})[i], [{}][i]), None => {ordinary} }}",
                            lanes
                                .unwrap_or_default()
                                .iter()
                                .map(|lane| format!("{lane}u32"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        None => ordinary,
                    };
                    format!(
                        "{}(std::array::from_fn(|i| {element}))",
                        lane_type_name(width)
                    )
                }
            }
            // An analog event takes effect at its instant, which this backend
            // cannot defer to; `ModelPlan::build` refuses a module carrying one
            // before it reaches here.
            CfgValueKind::Cross { .. } => {
                return Err(EmitError::UnsupportedStatefulOperator {
                    value,
                    operator: "cross",
                });
            }
            CfgValueKind::Above { .. } => {
                return Err(EmitError::UnsupportedStatefulOperator {
                    value,
                    operator: "above",
                });
            }
            CfgValueKind::Timer { .. } => {
                return Err(EmitError::UnsupportedStatefulOperator {
                    value,
                    operator: "timer",
                });
            }
            CfgValueKind::Limit {
                operator,
                proposed,
                candidate,
                ..
            } => format!(
                "{}({}, {}, {})",
                bindings.limit,
                bindings
                    .limit_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator)),
                self.numeric_operand(*proposed),
                self.numeric_operand(*candidate)
            ),
            CfgValueKind::LimitPrevious { operator, proposed } => format!(
                "{}({}, {})",
                bindings.limit_previous,
                bindings
                    .limit_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator)),
                self.numeric_operand(*proposed)
            ),
            CfgValueKind::Ddx { .. } => return Err(EmitError::UnresolvedDdx(value)),
            CfgValueKind::AbsDelay {
                operator,
                input,
                delay,
                max_delay,
            }
            | CfgValueKind::AbsDelayDerivative {
                operator,
                input,
                delay,
                max_delay,
                ..
            } => {
                let slot = bindings.filter_slots.get(operator).ok_or(
                    EmitError::UnsupportedStatefulOperator {
                        value,
                        operator: "absdelay",
                    },
                )?;
                let action = if bindings.frozen_filters {
                    "observe"
                } else {
                    "evaluate"
                };
                let point = format!(
                    "[{},{}]",
                    self.numeric_operand(*input),
                    self.numeric_operand(*delay)
                );
                let max = max_delay.map_or_else(
                    || "None".to_owned(),
                    |id| format!("Some({})", self.numeric_operand(id)),
                );
                let (mixed, direction) = match &self.function.values[usize::from(value)].kind {
                    CfgValueKind::AbsDelayDerivative {
                        input_derivative,
                        delay_derivative,
                        order,
                        ..
                    } => (*order == 2, Some([*input_derivative, *delay_derivative])),
                    _ => (false, None),
                };
                self.history_action(value,direction,|d|format!("self.histories.delay[{slot}].{action}::<{mixed}>(ctx,self.time,{point},{max},{d})"))
            }
            CfgValueKind::Transition {
                operator,
                input,
                timing,
            }
            | CfgValueKind::TransitionDerivative {
                operator,
                input,
                timing,
                ..
            } => {
                let slot = bindings.filter_slots.get(operator).ok_or(
                    EmitError::UnsupportedStatefulOperator {
                        value,
                        operator: "transition",
                    },
                )?;
                let action = if bindings.frozen_filters {
                    "observe"
                } else {
                    "evaluate"
                };
                let [td, tr, tf] = timing.map(|id| self.numeric_operand(id));
                let direction = match &self.function.values[usize::from(value)].kind {
                    CfgValueKind::TransitionDerivative {
                        input_derivative, ..
                    } => Some([*input_derivative]),
                    _ => None,
                };
                let point = format!("[{},{td},{tr},{tf}]", self.numeric_operand(*input));
                self.history_action(value, direction, |d| {
                    format!("self.histories.transition[{slot}].{action}(ctx,self.time,{point},{d})")
                })
            }
            CfgValueKind::Slew {
                operator,
                input,
                max_rise,
                ..
            }
            | CfgValueKind::SlewDerivative {
                operator,
                input,
                max_rise,
                ..
            } => {
                let slot = bindings.filter_slots.get(operator).ok_or(
                    EmitError::UnsupportedStatefulOperator {
                        value,
                        operator: "slew",
                    },
                )?;
                let action = if bindings.frozen_filters {
                    "observe"
                } else {
                    "evaluate"
                };
                let rise = self.numeric_operand(*max_rise);
                let (fall, direction) = match &self.function.values[usize::from(value)].kind {
                    CfgValueKind::SlewDerivative {
                        input_derivative,
                        max_rise_derivative,
                        max_fall,
                        max_fall_derivative,
                        ..
                    } => (
                        self.numeric_operand(*max_fall),
                        Some([
                            *input_derivative,
                            *max_rise_derivative,
                            *max_fall_derivative,
                        ]),
                    ),
                    CfgValueKind::Slew { max_fall, .. } => (
                        max_fall
                            .map_or_else(|| format!("-({rise})"), |id| self.numeric_operand(id)),
                        None,
                    ),
                    _ => unreachable!(),
                };
                let point = format!("[{},{rise},{fall}]", self.numeric_operand(*input));
                self.history_action(value, direction, |d| {
                    format!("self.histories.slew[{slot}].{action}(ctx,self.time,{point},{d})")
                })
            }
            CfgValueKind::LastCrossing {
                operator,
                input,
                direction,
            } => format!(
                "{}({}, {}, {})",
                bindings.last_crossing,
                bindings
                    .cross_slots
                    .get(operator)
                    .copied()
                    .unwrap_or_else(|| usize::from(*operator)),
                self.numeric_operand(*input),
                self.numeric_operand(*direction),
            ),
            CfgValueKind::Laplace {
                operator, input, ..
            } => {
                let slot = bindings.filter_slots.get(operator).ok_or(
                    EmitError::UnsupportedStatefulOperator {
                        value,
                        operator: "laplace filter",
                    },
                )?;
                let x = self.numeric_operand(*input);
                if bindings.frozen_filters {
                    format!("self.generated_laplace[{slot}].observe(ctx,{x})")
                } else {
                    format!(
                        "self.generated_laplace[{slot}].evaluate(ctx,self.ddt_coefficients,{x})"
                    )
                }
            }
            CfgValueKind::LaplaceDerivative {
                operator,
                input_derivative,
                ..
            } => {
                let slot = bindings.filter_slots.get(operator).ok_or(
                    EmitError::UnsupportedStatefulOperator {
                        value,
                        operator: "laplace filter",
                    },
                )?;
                let gain = if bindings.frozen_filters {
                    format!("self.generated_laplace[{slot}].dc_gain()")
                } else {
                    format!("self.generated_laplace[{slot}].gain(ctx,self.ddt_coefficients)")
                };
                let width = self.function.lanes_of(value).map_or(1, <[u32]>::len);
                if width == 1 {
                    format!("({gain} * ({}))", self.lane_element(*input_derivative, 0))
                } else {
                    format!(
                        "{{ let gain={gain}; {}(std::array::from_fn(|i|gain*({})[i])) }}",
                        lane_type_name(width),
                        self.operand(*input_derivative)
                    )
                }
            }
            CfgValueKind::Zi {
                operator,
                input,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                ..
            }
            | CfgValueKind::ZiDerivative {
                operator,
                input_derivative: input,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                ..
            } => {
                let slot = bindings.filter_slots.get(operator).ok_or(
                    EmitError::UnsupportedStatefulOperator {
                        value,
                        operator: "zi filter",
                    },
                )?;
                let derivative = matches!(
                    &self.function.values[usize::from(value)].kind,
                    CfgValueKind::ZiDerivative { .. }
                );
                // Supply definition operands lazily. The last two helper lanes
                // belong to the changing action and transition, passed separately.
                let operands = numerator
                    .operands()
                    .into_iter()
                    .chain(denominator.operands())
                    .chain([*period, *first_transition])
                    .map(|x| self.numeric_operand(x))
                    .collect::<Vec<_>>()
                    .join(",");
                let transition = self.numeric_operand(*transition);
                let action = if bindings.frozen_filters {
                    "observe"
                } else {
                    "evaluate"
                };
                let emit = |x: &str| {
                    format!(
                        "self.histories.zi[{slot}].{action}::<{derivative},_>(ctx,self.time,{x},{transition},||[{operands},0.0,0.0])"
                    )
                };
                let width = self.function.lanes_of(value).map_or(1, <[u32]>::len);
                if width == 1 {
                    emit(&self.lane_element(*input, 0))
                } else {
                    format!(
                        "{}(std::array::from_fn(|i|{}))",
                        lane_type_name(width),
                        emit(&format!("({})[i]", self.operand(*input)))
                    )
                }
            }
            CfgValueKind::EvaluationInputIndexed { base, len, index } => format!(
                "{}(&{}, {}, {base}usize, {len}usize)",
                bindings.evaluation_input_indexed,
                bindings.event_state,
                self.numeric_operand(*index)
            ),
            CfgValueKind::ArrayIndex { input, lower, len } => format!(
                "{}({}, {len}usize, {lower}i64)",
                bindings.array_index,
                self.numeric_operand(*input)
            ),
            CfgValueKind::IntegerArithmetic { op, left, right } => {
                let result = super::expr::integer_binary_result(
                    &format!("Int{op:?}"),
                    &self.numeric_operand(*left),
                    &self.numeric_operand(*right),
                );
                format!("{}({result})", bindings.integer_result)
            }
            CfgValueKind::IntegerBitwise { op, left, right } => {
                if *op == CfgIntegerBitwiseOp::Or
                    && matches!(
                        self.function.value(*right).kind,
                        CfgValueKind::RealConstant(0.0)
                    )
                {
                    let operand = self.numeric_operand(*left);
                    if self.function.value(*left).value_type == CfgValueType::Boolean {
                        return Ok(operand);
                    }
                    let result = super::expr::integer_cast_result(&operand);
                    return Ok(format!("{}({result})", bindings.integer_result));
                }
                let left = self.numeric_operand(*left);
                let right = self.numeric_operand(*right);
                let operation = match op {
                    CfgIntegerBitwiseOp::And => "BitAnd",
                    CfgIntegerBitwiseOp::Or => "BitOr",
                    CfgIntegerBitwiseOp::Xor => "BitXor",
                    CfgIntegerBitwiseOp::Shl => "Shl",
                    CfgIntegerBitwiseOp::Shr => "Shr",
                };
                let result = super::expr::integer_binary_result(operation, &left, &right);
                format!("{}({result})", bindings.integer_result)
            }
            CfgValueKind::IntegerBitwiseNot { input } => {
                let result = super::expr::integer_binary_result(
                    "BitXor",
                    &self.numeric_operand(*input),
                    "-1.0",
                );
                format!("{}({result})", bindings.integer_result)
            }
            CfgValueKind::ContributedCurrent { .. } => {
                return Err(EmitError::ContributedCurrentInGeneratedEmitter(value));
            }
            CfgValueKind::Unary { op, input } => self.unary_expression(*op, *input),
            CfgValueKind::Binary {
                op: CfgBinaryOp::CheckedValue,
                left,
                right,
            } => format!(
                "{}({}, {})",
                bindings.checked_value,
                self.numeric_operand(*left),
                self.numeric_operand(*right)
            ),
            CfgValueKind::Binary {
                op: CfgBinaryOp::DiscreteValue,
                left,
                right,
            } => format!(
                "{}({}, {})",
                bindings.discrete_value,
                self.numeric_operand(*left),
                self.numeric_operand(*right)
            ),
            CfgValueKind::Binary { op, left, right } => self.binary_expression(*op, *left, *right),
            CfgValueKind::SumProductsDiv { terms, divisor } => {
                let pairs = terms
                    .iter()
                    .map(|&(a, b)| (self.numeric_operand(a), self.numeric_operand(b)))
                    .collect::<Vec<_>>();
                product_quotient_expression(&pairs, &self.numeric_operand(*divisor))
            }
            CfgValueKind::LaneSumProductsDiv { terms, divisor } => {
                let width = self.function.lanes_of(value).map_or(0, <[u32]>::len);
                if width == 1 {
                    let pairs = terms
                        .iter()
                        .map(|&(input, scalar)| {
                            (self.lane_element(input, 0), self.numeric_operand(scalar))
                        })
                        .collect::<Vec<_>>();
                    product_quotient_expression(&pairs, &self.numeric_operand(*divisor))
                } else if width <= MAX_FIXED_LANE_WIDTH && terms.len() == 1 {
                    let (input, scalar) = terms[0];
                    format!(
                        "{}.product_div({},{})",
                        self.operand(input),
                        self.numeric_operand(scalar),
                        self.numeric_operand(*divisor)
                    )
                } else if width <= MAX_FIXED_LANE_WIDTH && terms.len() == 2 {
                    let [(left, left_scalar), (right, right_scalar)] = terms[..] else {
                        unreachable!("two quotient terms")
                    };
                    format!(
                        "{}.dot2q({},{},{},{})",
                        self.operand(left),
                        self.numeric_operand(left_scalar),
                        self.operand(right),
                        self.numeric_operand(right_scalar),
                        self.numeric_operand(*divisor)
                    )
                } else {
                    let pairs = terms
                        .iter()
                        .map(|&(input, scalar)| {
                            format!(
                                "(&{}.0,{})",
                                self.operand(input),
                                self.numeric_operand(scalar)
                            )
                        })
                        .collect::<Vec<_>>();
                    format!(
                        "{}(lanesq(&[{}],{}))",
                        lane_type_name(width),
                        pairs.join(","),
                        self.numeric_operand(*divisor)
                    )
                }
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => format!(
                "if {}{{{}}}else{{{}}}",
                self.operand(*condition),
                self.operand(*then_value),
                self.operand(*else_value)
            ),
            CfgValueKind::LaneSplat(constant) => {
                let width = self.function.lanes_of(value).map_or(0, <[u32]>::len);
                if width == 1 {
                    real_literal(*constant)
                } else {
                    format!(
                        "{}([{};{width}])",
                        lane_type_name(width),
                        real_literal(*constant)
                    )
                }
            }
            // The one packed form that is written out rather than called: which
            // lane lands where is a per-value permutation, not an operation.
            CfgValueKind::LaneWiden { input } => {
                let source = self.function.lanes_of(*input).unwrap_or(&[]);
                let elements: Vec<String> = self
                    .function
                    .lanes_of(value)
                    .unwrap_or(&[])
                    .iter()
                    .map(|lane| match source.iter().position(|held| held == lane) {
                        Some(position) => self.lane_element(*input, position),
                        None => "0.0".to_string(),
                    })
                    .collect();
                if elements.len() == 1 {
                    elements
                        .into_iter()
                        .next()
                        .unwrap_or_else(|| "0.0".to_string())
                } else {
                    format!(
                        "{}([{}])",
                        lane_type_name(elements.len()),
                        elements.join(",")
                    )
                }
            }
            CfgValueKind::LaneBinary { op, left, right } => {
                binary(*op, &self.operand(*left), &self.operand(*right))
            }
            CfgValueKind::LaneScalar { op, input, scalar } => {
                binary(*op, &self.operand(*input), &self.numeric_operand(*scalar))
            }
            CfgValueKind::LaneExtract { input, lane } => {
                let position = self.function.lane_position(*input, *lane).unwrap_or(0);
                self.lane_element(*input, position)
            }
            CfgValueKind::Staged { slot } => {
                let staged = format!("{}[{slot}]", bindings.staged);
                if self.function.value(value).value_type == CfgValueType::Boolean {
                    format!("{staged}!=0.0")
                } else {
                    staged
                }
            }
            CfgValueKind::Outer(index) => bindings.outer[*index as usize].clone(),

            CfgValueKind::FourStateConstant(_)
            | CfgValueKind::IntegerConstant(_)
            | CfgValueKind::DigitalArrayOffset { .. }
            | CfgValueKind::DigitalArrayRead { .. }
            | CfgValueKind::DigitalArrayBlockingWrite { .. }
            | CfgValueKind::DigitalPackedBlockingWrite { .. }
            | CfgValueKind::DigitalPackedNonblockingWrite { .. }
            | CfgValueKind::DigitalArrayNonblockingWrite { .. }
            | CfgValueKind::DigitalSignalRead { .. }
            | CfgValueKind::DigitalRealSignalRead { .. }
            | CfgValueKind::DigitalTime { .. }
            | CfgValueKind::DigitalDriverQuery { .. }
            | CfgValueKind::DigitalResolverDriverCount
            | CfgValueKind::DigitalResolverDriver { .. }
            | CfgValueKind::DigitalDelayTicks { .. }
            | CfgValueKind::DigitalRepeatCount { .. }
            | CfgValueKind::DigitalAnalogPotential { .. }
            | CfgValueKind::DigitalAnalogFlow { .. }
            | CfgValueKind::DigitalAnalogVariable { .. }
            | CfgValueKind::DigitalRealNegate { .. }
            | CfgValueKind::DigitalRealArithmetic { .. }
            | CfgValueKind::DigitalRealCompare { .. }
            | CfgValueKind::DigitalExpression { .. }
            | CfgValueKind::DigitalRealSelect { .. }
            | CfgValueKind::DigitalRealToBits { .. }
            | CfgValueKind::DigitalBitsToReal { .. }
            | CfgValueKind::DigitalIntegerToReal { .. }
            | CfgValueKind::DigitalRealToInteger { .. }
            | CfgValueKind::DigitalBitwise { .. }
            | CfgValueKind::DigitalBitwiseNot { .. }
            | CfgValueKind::DigitalToTwoState { .. }
            | CfgValueKind::DigitalLogical { .. }
            | CfgValueKind::DigitalLogicalNot { .. }
            | CfgValueKind::DigitalEquality { .. }
            | CfgValueKind::DigitalCaseMatch { .. }
            | CfgValueKind::DigitalRelational { .. }
            | CfgValueKind::DigitalArithmetic { .. }
            | CfgValueKind::DigitalPower { .. }
            | CfgValueKind::DigitalShift { .. }
            | CfgValueKind::DigitalPartSelect { .. }
            | CfgValueKind::DigitalBitSelect { .. }
            | CfgValueKind::DigitalIndexedPartSelect { .. }
            | CfgValueKind::DigitalPackedUpdate { .. }
            | CfgValueKind::DigitalConcat { .. }
            | CfgValueKind::DigitalSelect { .. }
            | CfgValueKind::DigitalBlockingWrite { .. }
            | CfgValueKind::DigitalNonblockingWrite { .. }
            | CfgValueKind::DigitalDriverWrite { .. }
            | CfgValueKind::DigitalSystemTask { .. }
            | CfgValueKind::DigitalSystemFunction { .. }
            | CfgValueKind::DigitalCallOutput { .. }
            | CfgValueKind::DigitalPure { .. }
            | CfgValueKind::DigitalCall { .. }
            | CfgValueKind::DigitalRoutineOutput { .. }
            | CfgValueKind::DigitalRoutineCompleted
            | CfgValueKind::DigitalUnwinding { .. }
            | CfgValueKind::DigitalOverride { .. }
            | CfgValueKind::FrameSlotRead { .. }
            | CfgValueKind::FrameSlotWrite { .. } => {
                return Err(EmitError::DigitalValueInAnalogEmitter(value));
            }
        })
    }

    /// A scalar operand can be broadcast into any derivative column.
    fn history_action<const N: usize>(
        &self,
        value: ValueId,
        direction: Option<[ValueId; N]>,
        emit: impl FnOnce(&str) -> String,
    ) -> String {
        let Some(direction) = direction else {
            return emit("None");
        };
        let width = self.function.lanes_of(value).map_or(1, <[u32]>::len);
        let components = direction.map(|id| {
            if width == 1 || self.function.lanes_of(id).is_none_or(|s| s.len() <= 1) {
                self.lane_element(id, 0)
            } else {
                format!("({})[i]", self.operand(id))
            }
        });
        let action = emit(&format!("Some([{}])", components.join(",")));
        if width == 1 {
            action
        } else {
            format!(
                "{}(std::array::from_fn(|i|{action}))",
                lane_type_name(width)
            )
        }
    }

    fn lane_element(&self, value: ValueId, position: usize) -> String {
        let operand = self.operand(value);
        if self
            .function
            .lanes_of(value)
            .is_none_or(|lanes| lanes.len() == 1)
        {
            operand
        } else {
            format!("{operand}[{position}]")
        }
    }
}

fn predecessor_counts(function: &CfgFunction) -> Vec<usize> {
    let mut counts = vec![0usize; function.blocks.len()];
    for block in &function.blocks {
        for successor in block.successors() {
            counts[usize::from(successor)] += 1;
        }
    }
    counts
}

/// Blocks that some edge jumps backwards into.
pub(super) fn back_edge_targets(function: &CfgFunction) -> HashSet<BlockId> {
    // Depth-first, tracking the stack: a successor already on the stack is
    // reached by a back edge and is therefore a loop header.
    let mut headers = HashSet::new();
    let mut state: HashMap<BlockId, u8> = HashMap::new();
    let mut stack = vec![(function.entry, 0usize)];
    state.insert(function.entry, 1);
    while let Some((block, index)) = stack.pop() {
        let successors = function.block(block).successors();
        if index < successors.len() {
            stack.push((block, index + 1));
            let successor = successors[index];
            match state.get(&successor) {
                Some(1) => {
                    headers.insert(successor);
                }
                Some(_) => {}
                None => {
                    state.insert(successor, 1);
                    stack.push((successor, 0));
                }
            }
        } else {
            state.insert(block, 2);
        }
    }
    headers
}

/// Arguments reaching each block parameter, indexed by value id.
fn incoming_block_arguments(function: &CfgFunction) -> Vec<Vec<ValueId>> {
    let mut incoming = vec![Vec::new(); function.values.len()];
    let mut record = |target: BlockId, args: &[ValueId]| {
        for (parameter, argument) in function.block(target).params.iter().zip(args) {
            incoming[usize::from(*parameter)].push(*argument);
        }
    };
    for block in &function.blocks {
        match &block.terminator {
            CfgTerminator::Jump { target, args } => record(*target, args),
            CfgTerminator::Branch {
                then_target,
                then_args,
                else_target,
                else_args,
                ..
            } => {
                record(*then_target, then_args);
                record(*else_target, else_args);
            }
            CfgTerminator::Return | CfgTerminator::Wait { .. } | CfgTerminator::Unset => {}
        }
    }
    incoming
}

fn mark_live(value: ValueId, live: &mut [bool], worklist: &mut Vec<ValueId>) {
    let slot = &mut live[usize::from(value)];
    if !*slot {
        *slot = true;
        worklist.push(value);
    }
}

/// Close liveness over ordinary operands and SSA merge inputs.
fn propagate_value_liveness(
    function: &CfgFunction,
    incoming: &[Vec<ValueId>],
    live: &mut [bool],
    worklist: &mut Vec<ValueId>,
) {
    while let Some(value) = worklist.pop() {
        for operand in function.value(value).kind.operands() {
            mark_live(operand, live, worklist);
        }
        if matches!(function.value(value).kind, CfgValueKind::BlockParameter) {
            for argument in &incoming[usize::from(value)] {
                mark_live(*argument, live, worklist);
            }
        }
    }
}

/// A literal that reads back as exactly this value.
fn product_quotient_expression(terms: &[(String, String)], divisor: &str) -> String {
    match terms {
        [(a, b)] => format!("muldiv({a},{b},{divisor})"),
        [(a, b), (c, d)] => format!("dot2q({a},{b},{c},{d},{divisor})"),
        _ => {
            let pairs = terms
                .iter()
                .map(|(a, b)| format!("[{a},{b}]"))
                .collect::<Vec<_>>();
            format!("sum_products_div(&[{}],{divisor})", pairs.join(","))
        }
    }
}

fn real_literal(value: f64) -> String {
    if value.is_nan() {
        return "f64::NAN".into();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "f64::NEG_INFINITY".into()
        } else {
            "f64::INFINITY".into()
        };
    }
    // Both `Display` forms use Rust's shortest round-tripping conversion. Plain
    // decimal wins for small integers and ordinary fractions, while scientific
    // notation wins for large magnitudes. The explicit type is required when a
    // generated binding is only used as a float-method receiver; Rust otherwise
    // leaves that binding ambiguous between f32 and f64.
    let decimal = value.to_string();
    let scientific = format!("{value:e}");
    let shortest = if decimal.len() <= scientific.len() {
        decimal
    } else {
        scientific
    };
    format!("{shortest}f64")
}

/// A short, deterministic Rust identifier for an otherwise meaningless local.
///
/// Keep the first character uppercase to separate locals from runtime
/// bindings. The remaining digits use all ASCII alphanumerics, so over
/// 100,000 live SSA names fit in three bytes in the largest models.
fn compact_local_name(mut ordinal: usize) -> String {
    const SUFFIX: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut encoded = [0u8; 14];
    let mut cursor = encoded.len() - 1;
    while ordinal >= 26 {
        ordinal -= 26;
        encoded[cursor] = SUFFIX[ordinal % SUFFIX.len()];
        ordinal /= SUFFIX.len();
        cursor -= 1;
    }
    encoded[cursor] = b'A' + ordinal as u8;
    std::str::from_utf8(&encoded[cursor..])
        .expect("the compact local alphabet contains only ASCII")
        .to_owned()
}

/// A binding must not shadow a constructor, variant or the Rust Self type.
fn reserved_binding(name: &str) -> bool {
    matches!(name, "Self" | "Some" | "None" | "Ok" | "Err" | "Lanes")
        || name.strip_prefix('L').is_some_and(|digits| {
            !digits.is_empty()
                && digits.as_bytes()[0].is_ascii_digit()
                && digits.bytes().all(|b| b.is_ascii_digit())
        })
}

fn unary(op: CfgUnaryOp, input: &str) -> String {
    match op {
        CfgUnaryOp::FreezeDerivative => input.to_string(),
        CfgUnaryOp::Neg => format!("-{input}"),
        CfgUnaryOp::Not => format!("!({input})"),
        CfgUnaryOp::Exp => format!("{input}.va_exp()"),
        CfgUnaryOp::LimExp => format!("rspice_limexp({input})"),
        CfgUnaryOp::LimitedExp => format!("rspice_limited_exp({input})"),
        CfgUnaryOp::LimitedExpDerivative => format!("rspice_limited_exp_derivative({input})"),
        CfgUnaryOp::Ln => format!("{input}.va_ln()"),
        CfgUnaryOp::Log10 => format!("{input}.va_log10()"),
        CfgUnaryOp::Sqrt => format!("{input}.sqrt()"),
        CfgUnaryOp::Abs => format!("{input}.abs()"),
        CfgUnaryOp::Sin => format!("{input}.va_sin()"),
        CfgUnaryOp::Cos => format!("{input}.va_cos()"),
        CfgUnaryOp::Tan => format!("{input}.va_tan()"),
        CfgUnaryOp::Sinh => format!("{input}.va_sinh()"),
        CfgUnaryOp::Cosh => format!("{input}.va_cosh()"),
        CfgUnaryOp::Tanh => format!("{input}.va_tanh()"),
        CfgUnaryOp::Asin => format!("{input}.va_asin()"),
        CfgUnaryOp::Acos => format!("{input}.va_acos()"),
        CfgUnaryOp::Atan => format!("{input}.va_atan()"),
        CfgUnaryOp::Asinh => format!("{input}.va_asinh()"),
        CfgUnaryOp::Acosh => format!("{input}.va_acosh()"),
        CfgUnaryOp::Atanh => format!("{input}.va_atanh()"),
        CfgUnaryOp::ExpM1 => format!("{input}.va_exp_m1()"),
        CfgUnaryOp::Ln1p => format!("{input}.va_ln_1p()"),
        CfgUnaryOp::Floor => format!("{input}.floor()"),
        CfgUnaryOp::Ceil => format!("{input}.ceil()"),
    }
}

fn binary(op: CfgBinaryOp, left: &str, right: &str) -> String {
    match op {
        CfgBinaryOp::CheckedValue => format!("checked_derivative_value({left}, {right})"),
        CfgBinaryOp::DiscreteValue => format!("checked_discrete_value({left}, {right})"),
        CfgBinaryOp::Add => format!("{left}+{right}"),
        CfgBinaryOp::Sub if right.starts_with('-') => format!("{left}- {right}"),
        CfgBinaryOp::Sub => format!("{left}-{right}"),
        CfgBinaryOp::Mul => format!("{left}*{right}"),
        CfgBinaryOp::Div => format!("{left}/{right}"),
        CfgBinaryOp::Mod => format!("{left}%{right}"),
        CfgBinaryOp::ExpTail => {
            format!("if {left}< -709.0{{({left}+709.0).va_exp()}}else{{{right}}}")
        }
        CfgBinaryOp::RemainderQuotient => format!("remainder_quotient({left},{right})"),
        CfgBinaryOp::Pow => format!("{left}.va_powf({right})"),
        CfgBinaryOp::Hypot => format!("{left}.va_hypot({right})"),
        CfgBinaryOp::Atan2 => format!("{left}.va_atan2({right})"),
        CfgBinaryOp::Min => super::expr::extremum_value_expr(left, right, true),
        CfgBinaryOp::Max => super::expr::extremum_value_expr(left, right, false),
        CfgBinaryOp::Eq => format!("{left}=={right}"),
        CfgBinaryOp::Ne => format!("{left}!={right}"),
        // Rust tokenizes `<-` as a single token.
        CfgBinaryOp::Lt if right.starts_with('-') => format!("{left}< {right}"),
        CfgBinaryOp::Lt => format!("{left}<{right}"),
        CfgBinaryOp::Le => format!("{left}<={right}"),
        CfgBinaryOp::Gt => format!("{left}>{right}"),
        CfgBinaryOp::Ge => format!("{left}>={right}"),
        CfgBinaryOp::And => format!("{left}&&{right}"),
        CfgBinaryOp::Or => format!("{left}||{right}"),
    }
}

/// Whether substituting a constant is no larger than binding it once.
///
/// A compact binding costs `let `, `=`, `;\n`, the expression, and its name.
/// Every use also costs the name. Assuming the
/// shortest possible one-byte name makes this conservative: when it returns
/// true, substitution cannot increase generated source after dense naming.
fn constant_inlining_saves_source(expression_len: usize, uses: usize) -> bool {
    if uses == 0 {
        return false;
    }
    uses.saturating_mul(expression_len)
        <= 8usize.saturating_add(expression_len).saturating_add(uses)
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_FIXED_LANE_WIDTH, RUNTIME_PRELUDE, compact_local_name, constant_inlining_saves_source,
        lane_type_name, real_literal,
    };

    #[test]
    fn parallel_copies_notice_a_late_read_of_the_first_destination() {
        let id = super::ValueId::new;
        for n in [2, 16, 17, 1024] {
            let mut pairs: Vec<_> = (0..n).map(|i| (id(i), id(i + n))).collect();
            assert!(!super::edge_copies_overlap(&pairs));
            pairs.last_mut().unwrap().1 = id(0);
            assert!(super::edge_copies_overlap(&pairs));
        }
    }

    #[test]
    fn outlined_branches_propagate_loop_aborts_across_nested_and_adjacent_regions() {
        use super::{Boundary::*, Outlines};

        let mut source = "return;\na();\nreturn;\nb();\nc();\nreturn;\n".to_owned();
        let outer = source.find("a()").unwrap();
        let inner = source.find("return;\nb").unwrap();
        let next = source.find("c()").unwrap();
        let end = source.rfind("return").unwrap();
        // Regions are recorded as they close. The inner and outer branches
        // end together, just before a new top-level branch begins.
        Outlines {
            covered: end - outer,
            edits: vec![
                ("return".len(), Abort),
                (inner + "return".len(), Abort),
                (inner, Enter("y,".into())),
                (next, Leave("y,".into())),
                (outer, Enter("x,".into())),
                (next, Leave("x,".into())),
                (next, Enter("z,".into())),
                (end, Leave("z,".into())),
                (end + "return".len(), Abort),
            ],
        }
        .finish(&mut source);
        assert_eq!(
            source,
            concat!(
                "return;\nlet Some((x,))=(||{\na();\n",
                "let Some((y,))=(||{\nreturn None;\nb();\n",
                "Some((y,))\n})()else{return None;};\n",
                "Some((x,))\n})()else{return;};\n",
                "let Some((z,))=(||{\nc();\nSome((z,))\n})()else{return;};\n",
                "return;\n",
            )
        );
    }

    #[test]
    fn adjacent_bindings_share_space_without_crossing_effects_or_line_limits() {
        let mut source = String::new();
        let mut bindings = super::BindingLine::default();
        for _ in 0..9 {
            bindings.write(&mut source, "let A=1;");
        }
        source.push_str("save(A);\n");
        bindings.write(&mut source, "let B=2;");
        bindings.write(&mut source, &format!("let C={}1;", "0".repeat(82)));
        let lines = source.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "let A=1;".repeat(8));
        assert_eq!(lines[1..4], ["let A=1;", "save(A);", "let B=2;"]);
        assert!(lines.iter().all(|line| line.len() <= 96));
    }

    #[test]
    fn compact_infix_preserves_signed_operand_token_boundaries() {
        use super::{CfgBinaryOp as Op, binary};
        assert_eq!(binary(Op::Add, "A", "B"), "A+B");
        assert_eq!(binary(Op::Lt, "A", "-0.5f64"), "A< -0.5f64");
        assert_eq!(binary(Op::Sub, "A", "-B"), "A- -B");
    }

    #[test]
    fn compact_local_names_are_unique_across_suffix_boundaries() {
        assert_eq!(compact_local_name(0), "A");
        assert_eq!(compact_local_name(25), "Z");
        assert_eq!(compact_local_name(26), "AA");
        assert_eq!(compact_local_name(51), "AZ");
        assert_eq!(compact_local_name(52), "Aa");
        assert_eq!(compact_local_name(87), "A9");
        assert_eq!(compact_local_name(88), "BA");
        assert_eq!(compact_local_name(1638), "AAA");
        let names = (0..110_000)
            .map(compact_local_name)
            .filter(|name| !super::reserved_binding(name))
            .collect::<Vec<_>>();
        let unique = names
            .iter()
            .map(String::as_str)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(names.len(), unique.len());
        for reserved in ["Self", "L2", "L32", "Ok", "Some", "None", "Err"] {
            assert!(!unique.contains(reserved));
        }
    }

    #[test]
    fn constant_inlining_uses_a_conservative_source_cost() {
        // A six-byte `0.0f64` is smaller through two uses, even if the binding
        // would have had the shortest possible local name.
        assert!(constant_inlining_saves_source(6, 1));
        assert!(constant_inlining_saves_source(6, 2));
        assert!(!constant_inlining_saves_source(6, 3));
        assert!(!constant_inlining_saves_source(6, 4));

        // A longer literal is no larger through two uses.
        assert!(constant_inlining_saves_source(10, 1));
        assert!(constant_inlining_saves_source(10, 2));
        assert!(!constant_inlining_saves_source(10, 3));
        assert!(!constant_inlining_saves_source(6, 0));
    }

    #[test]
    fn real_literals_choose_the_shortest_exact_spelling() {
        assert_eq!(real_literal(0.0), "0f64");
        assert_eq!(real_literal(1.0), "1f64");
        assert_eq!(real_literal(1e20), "1e20f64");

        for value in [
            -0.0,
            0.1,
            -1.234_567_890_123_456_7,
            f64::MIN_POSITIVE,
            f64::MAX,
        ] {
            let literal = real_literal(value);
            let parsed: f64 = literal
                .strip_suffix("f64")
                .expect("generated literal carries its type")
                .parse()
                .expect("generated literal parses as f64");
            assert_eq!(parsed.to_bits(), value.to_bits(), "{literal}");
        }
    }

    #[test]
    fn packed_lane_widths_select_fixed_types_and_retain_a_bounded_fallback() {
        assert_eq!(lane_type_name(2), "L2");
        assert_eq!(lane_type_name(3), "L3");
        assert_eq!(lane_type_name(MAX_FIXED_LANE_WIDTH), "L32");
        assert_eq!(lane_type_name(MAX_FIXED_LANE_WIDTH + 1), "Lanes");

        let fixed = RUNTIME_PRELUDE
            .split("macro_rules! define_fixed_lanes")
            .nth(1)
            .and_then(|source| source.split("define_fixed_lanes!(L2").next())
            .expect("standalone prelude contains fixed lane definitions");
        assert!(!fixed.contains("while "));
        assert!(
            !fixed
                .lines()
                .any(|line| line.trim_start().starts_with("for "))
        );
    }
}
