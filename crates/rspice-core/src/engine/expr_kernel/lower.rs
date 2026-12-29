//! Lowering one behavioural expression into the kernels its owner calls.
//!
//! The value kernel is what the bytecode VM computes: the program's
//! instructions run on a stack of kernel values instead of doubles, which
//! reproduces the VM exactly, an instruction that finds too few operands
//! included. The linearization kernel adds what the derivative evaluator
//! computes for every node and branch input at once: its value, whether it
//! abandons the derivative, and one derivative per input, each built from
//! the same rule the evaluator applies to the same operands. The direction
//! kernel is the derivative evaluator along a direction the caller gives,
//! one derivative for every node input's rate. The physical kernel is the
//! evaluator toward each input as a physical event coordinate, and toward
//! time, each derivative abandoned on its own.
//!
//! Every literal of the program is a parameter, so expressions that differ
//! only in their numbers share one kernel. Everything the evaluators read
//! from their context is a variable the host writes before the call.

use crate::config::ExpressionDialect;
use crate::expr::{
    BinaryOp, CompiledExpr, EXPR_ZERO_TOLERANCE, Expr, Function, Instruction,
    LOGARITHM_MIN_ARGUMENT, LogarithmDomain, LookupTable, TimeDerivatives, UnaryOp,
    XYCE_ATANH_EPSILON, XYCE_TANH_SATURATION_THRESHOLD, constant_over_time,
};
use rspice_veriloga::spice_kernel::{
    Comparison, ExtendedFunction, Input, JetOp, Kernel, KernelBuilder, KnotTable, Knots,
    LocalFunction, LookupFunction, Part, ScaledOp, SpiceCall, SpiceFunction, SpiceOp, SpiceRule,
    SpiceWaveform, TableFunction, Value as Node,
};
use rspice_veriloga_runtime::spice_expr::DEFAULT_RANDOM_SEED;
use rustc_hash::FxHashMap;
use std::sync::Arc;

mod taylor;

/// The variables every kernel reads, by slot: the context the evaluators
/// read, then three per `sdt` occurrence (its accepted time, input and
/// integral).
pub(super) mod variable {
    pub(crate) const TIME: usize = 0;
    pub(crate) const FREQUENCY: usize = 1;
    pub(crate) const TEMPERATURE: usize = 2;
    pub(crate) const GMIN: usize = 3;
    pub(crate) const THERMAL_VOLTAGE: usize = 4;
    pub(crate) const SMALL_SIGNAL: usize = 5;
    /// The first `sdt` occurrence's accepted time.
    pub(crate) const SDT: usize = 6;
}

/// A kernel an expression can have, by its place among a shape's kernels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Entry {
    /// What the bytecode VM computes.
    Value,
    /// The VM's value and the derivative evaluator's toward every input.
    Linearize,
    /// The derivative evaluator's along a direction.
    Direction,
    /// The derivative evaluator's toward each input as a physical event
    /// coordinate, then toward time, each with its own abandonment.
    Physical,
    /// What the bytecode VM computes, and its running rounding-error bound,
    /// as the VM's own walk carries it instruction by instruction.
    Rounding,
    /// A time expression's Taylor jets, a call per instruction to the tape
    /// bound for the call, then what the bytecode VM computes.
    Jets,
    /// A time expression's Taylor jets through [`Layout::taylor_order`],
    /// their arithmetic inline, whether every step stayed on the ordinary
    /// path the inline arithmetic reproduces, then what the bytecode VM
    /// computes.
    Taylor,
}

impl Entry {
    pub(super) const ALL: [Self; 7] = [
        Self::Value,
        Self::Linearize,
        Self::Direction,
        Self::Physical,
        Self::Rounding,
        Self::Jets,
        Self::Taylor,
    ];
}

/// The kernels an expression's owner calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Entries(u8);

impl Entries {
    /// A source's value, and its value with every partial.
    pub(super) const SOURCE: Self = Self(1 << Entry::Value as u8 | 1 << Entry::Linearize as u8);
    /// A value alone.
    pub(super) const VALUE: Self = Self(1 << Entry::Value as u8);
    /// A derivative along a direction alone.
    pub(super) const DIRECTION: Self = Self(1 << Entry::Direction as u8);
    /// The value's rounding bound alone.
    pub(super) const ROUNDING: Self = Self(1 << Entry::Rounding as u8);
    /// A behavioural source's: a source's, and the rounding bound of its
    /// value, which its residual check reads. That one compiles on the
    /// check's first call, since the check rarely asks.
    pub(super) const BEHAVIORAL_SOURCE: Self = Self::SOURCE.with(Self::ROUNDING);

    /// `entry` alone.
    pub(super) const fn only(entry: Entry) -> Self {
        Self(1 << entry as u8)
    }

    pub(super) fn has(self, entry: Entry) -> bool {
        self.0 & 1 << entry as u8 != 0
    }

    /// These entries and `other`'s.
    pub(super) const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// These entries less `other`'s.
    pub(super) const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

/// Where a kernel's variables and outputs sit, and what its partials are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Layout {
    /// Node inputs, and so node partials.
    pub(super) nodes: usize,
    /// Branch inputs, and so branch partials.
    pub(super) branches: usize,
    /// `sdt` occurrences.
    pub(super) sdt: usize,
    /// Whether the derivative evaluator abandons every partial.
    pub(super) abandon: Abandon,
    /// Whether it abandons the derivative along a direction.
    pub(super) direction_abandon: Abandon,
    /// The context variables either kernel reads, one bit per slot below
    /// [`variable::SDT`]; the caller writes only these.
    pub(super) environment: u8,
    /// The variables each kernel, by [`Entry`], uses past its outputs and
    /// inputs: where a table of many computed knots keeps them.
    pub(super) scratch: [usize; Entry::ALL.len()],
    /// The highest Taylor coefficient the Taylor kernel computes; zero for
    /// a shape with no Taylor kernel.
    pub(super) taylor_order: usize,
    /// Whether every derivative, read or written, is its two parts, a value
    /// and an exponent, as the extended-range arithmetic keeps it.
    pub(super) extended: bool,
}

/// When the derivative evaluator abandons the partials.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Abandon {
    Never,
    Always,
    /// The linearization kernel writes the flag.
    AtRuntime,
}

impl Layout {
    /// How many variables precede the outputs.
    pub(super) fn inputs(&self) -> usize {
        variable::SDT + 3 * self.sdt
    }

    /// The VM's raw value.
    pub(super) fn value(&self) -> usize {
        self.inputs()
    }

    /// The trial input `sdt` occurrence `index` leaves; its trial integral
    /// follows it.
    pub(super) fn sdt_trial(&self, index: usize) -> usize {
        self.value() + 1 + 2 * index
    }

    /// The abandon flag, 1 or 0, of the linearization kernel.
    pub(super) fn abandon_flag(&self) -> usize {
        self.sdt_trial(self.sdt)
    }

    /// The derivative evaluator's own value.
    pub(super) fn walked_value(&self) -> usize {
        self.abandon_flag() + 1
    }

    /// The first partial; the node partials come first, then the branch
    /// partials. The direction kernel's one derivative is here too.
    pub(super) fn partials(&self) -> usize {
        self.walked_value() + 1
    }

    /// How many doubles carry one derivative.
    pub(super) fn parts(&self) -> usize {
        1 + usize::from(self.extended)
    }

    /// The exponent of the linearization's partial `index`, in the extended
    /// range.
    pub(super) fn partial_exponent(&self, index: usize) -> usize {
        self.partials() + self.nodes + self.branches + index
    }

    /// The exponent of the direction kernel's derivative, in the extended
    /// range.
    pub(super) fn direction_exponent(&self) -> usize {
        self.partials() + 1
    }

    /// The direction kernel's rate for node input `index`, which it reads.
    pub(super) fn seed(&self, index: usize) -> usize {
        self.partials() + self.parts() + index
    }

    /// The exponent of [`Self::seed`], in the extended range.
    pub(super) fn seed_exponent(&self, index: usize) -> usize {
        self.seed(self.nodes) + index
    }

    /// How many variables the value kernel needs.
    pub(super) fn value_variables(&self) -> usize {
        self.abandon_flag() + self.scratch[0]
    }

    /// How many variables the linearization kernel needs.
    pub(super) fn linearize_variables(&self) -> usize {
        self.partials() + self.parts() * (self.nodes + self.branches) + self.scratch[1]
    }

    /// How many variables the direction kernel needs.
    pub(super) fn direction_variables(&self) -> usize {
        self.seed(self.parts() * self.nodes) + self.scratch[2]
    }

    /// The physical kernel's abandon flag, 1 or 0, toward input `index`,
    /// the node inputs first, or toward time at the index past the inputs;
    /// the derivative follows it, by its parts.
    pub(super) fn physical(&self, index: usize) -> usize {
        self.partials() + (1 + self.parts()) * index
    }

    /// How many variables the physical kernel needs.
    pub(super) fn physical_variables(&self) -> usize {
        self.physical(self.nodes + self.branches + 1) + self.scratch[3]
    }

    /// The rounding kernel's bound of the VM's raw value.
    pub(super) fn rounding_bound(&self) -> usize {
        self.abandon_flag()
    }

    /// How many variables the rounding kernel needs.
    pub(super) fn rounding_variables(&self) -> usize {
        self.rounding_bound() + 1 + self.scratch[4]
    }

    /// The status the jets kernel's last step returned.
    pub(super) fn jet_status(&self) -> usize {
        self.abandon_flag()
    }

    /// How many variables the jets kernel needs.
    pub(super) fn jets_variables(&self) -> usize {
        self.jet_status() + 1 + self.scratch[5]
    }

    /// The Taylor kernel's flag, 1 where a step left the ordinary path its
    /// inline arithmetic reproduces, otherwise 0.
    pub(super) fn taylor_flag(&self) -> usize {
        self.abandon_flag()
    }

    /// The Taylor kernel's derivative of order `order`, its coefficient
    /// times `order!`.
    pub(super) fn taylor_derivative(&self, order: usize) -> usize {
        self.taylor_flag() + 1 + order
    }

    /// How many variables the Taylor kernel needs.
    pub(super) fn taylor_variables(&self) -> usize {
        self.taylor_derivative(self.taylor_order + 1) + self.scratch[6]
    }

    /// How many variables `entry`'s kernel needs.
    fn variables(&self, entry: Entry) -> usize {
        match entry {
            Entry::Value => self.value_variables(),
            Entry::Linearize => self.linearize_variables(),
            Entry::Direction => self.direction_variables(),
            Entry::Physical => self.physical_variables(),
            Entry::Rounding => self.rounding_variables(),
            Entry::Jets => self.jets_variables(),
            Entry::Taylor => self.taylor_variables(),
        }
    }
}

/// An expression lowered into the kernels its owner calls.
pub(super) struct Lowered {
    /// The kernels, by [`Entry`]; `None` for one the owner does not call.
    pub(super) kernels: [Option<Kernel>; Entry::ALL.len()],
    /// The literals, by parameter slot.
    pub(super) pool: Vec<f64>,
    /// The inline tables of literal knots, by index.
    pub(super) knots: Vec<KnotTable>,
    pub(super) layout: Layout,
    /// The `sdt` occurrences the program runs, whose trial state the
    /// kernels write; the virtual machine leaves the others' alone.
    pub(super) sdt: Vec<usize>,
}

/// A construct the lowering has no kernel for. No expression the parser
/// builds reaches one; the builder refuses the circuit if one does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unsupported(pub(crate) String);

/// Lower `program`, compiled from `source`, into the kernels of `entries`,
/// for the dialect and logarithm domain its evaluators run in.
pub(super) fn lower(
    program: &CompiledExpr,
    source: &Expr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    entries: Entries,
) -> Result<Lowered, Unsupported> {
    let derivatives = Derivatives::Ordinary;
    lower_with(program, source, dialect, domain, entries, derivatives)
}

/// What a kernel's derivatives are, and what carries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Derivatives {
    /// Plain doubles; a derivative that leaves their range fails the call.
    Ordinary,
    /// Each a value and an exponent, which hold every derivative.
    Extended,
    /// A Taylor kernel's over time, through this order.
    Taylor(usize),
}

/// [`lower`], with the kernels' derivatives as `derivatives` says.
pub(super) fn lower_with(
    program: &CompiledExpr,
    source: &Expr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    entries: Entries,
    derivatives: Derivatives,
) -> Result<Lowered, Unsupported> {
    let tables = table_order(source);
    if tables.len() != program.lookup_tables.len()
        || tables
            .iter()
            .zip(&program.lookup_tables)
            .any(|(table, compiled)| !Arc::ptr_eq(&table.points, &compiled.points))
    {
        return Err(Unsupported(
            "a lookup table the program does not hold in source order".into(),
        ));
    }
    if program.instructions.iter().any(
        |instruction| matches!(instruction, Instruction::Sdt(index) if *index >= program.sdt_count),
    ) {
        return Err(Unsupported(
            "an sdt occurrence outside the program's integral state".into(),
        ));
    }
    let lanes = |map: &std::collections::HashMap<String, usize>| {
        map.values().map(|index| index + 1).max().unwrap_or(0)
    };
    let mut layout = Layout {
        nodes: lanes(&program.node_map),
        branches: lanes(&program.branch_map),
        sdt: program.sdt_count,
        abandon: Abandon::Never,
        direction_abandon: Abandon::Never,
        environment: 0,
        scratch: [0; Entry::ALL.len()],
        taylor_order: match derivatives {
            Derivatives::Taylor(order) if entries.has(Entry::Taylor) => order,
            _ => 0,
        },
        extended: derivatives == Derivatives::Extended,
    };
    if entries.has(Entry::Direction) && layout.branches != 0 {
        return Err(Unsupported(
            "a derivative along a direction of an expression that reads a branch current".into(),
        ));
    }
    let mut pool = Pool::default();
    let mut knots = KnotPool::default();
    let mut kernels: [Option<Kernel>; Entry::ALL.len()] = std::array::from_fn(|_| None);
    let mut sdt = Vec::new();

    for entry in Entry::ALL {
        if !entries.has(entry) {
            continue;
        }
        let family = match entry {
            Entry::Direction => Family::Direction,
            // Each walk sets its own.
            Entry::Physical => Family::Time,
            Entry::Value | Entry::Linearize | Entry::Rounding | Entry::Jets | Entry::Taylor => {
                Family::Newton
            }
        };
        let mut lowering = Lowering::new(
            program, dialect, domain, &mut pool, &mut knots, layout, &tables, family,
        );
        if entry == Entry::Physical {
            lowering.physical(source)?;
            layout.environment |= lowering.environment;
            kernels[entry as usize] = Some(lowering.finish()?);
            continue;
        }
        if entry == Entry::Rounding {
            let (value, bound) = lowering.vm_bounded()?;
            lowering.builder.output(layout.value(), value);
            lowering.builder.output(layout.rounding_bound(), bound);
            layout.environment |= lowering.environment;
            kernels[entry as usize] = Some(lowering.finish()?);
            continue;
        }
        if entry == Entry::Jets {
            let (status, value) = lowering.jets()?;
            lowering.builder.output(layout.value(), value);
            lowering.builder.output(layout.jet_status(), status);
            layout.environment |= lowering.environment;
            kernels[entry as usize] = Some(lowering.finish()?);
            continue;
        }
        if entry == Entry::Taylor {
            let (derivatives, flag, value) = lowering.taylor(layout.taylor_order)?;
            lowering.builder.output(layout.value(), value);
            lowering.builder.output(layout.taylor_flag(), flag);
            for (order, derivative) in derivatives.into_iter().enumerate() {
                lowering
                    .builder
                    .output(layout.taylor_derivative(order), derivative);
            }
            layout.environment |= lowering.environment;
            kernels[entry as usize] = Some(lowering.finish()?);
            continue;
        }
        if entry != Entry::Direction {
            let value = lowering.vm()?;
            lowering.builder.output(layout.value(), value);
            if sdt.is_empty() {
                sdt = std::mem::take(&mut lowering.sdt);
                sdt.sort_unstable();
            }
        }
        if entry != Entry::Value {
            let lanes = lowering.lanes();
            let abandon = match lowering.walk(source)? {
                Ok(walked) => {
                    let abandon = walked
                        .abandon
                        .map(|flag| (flag, lowering.builder.constant_value(flag)));
                    let abandon = match abandon {
                        None | Some((_, Some(0.0))) => Abandon::Never,
                        Some((_, Some(_))) => Abandon::Always,
                        Some((_, None)) => Abandon::AtRuntime,
                    };
                    if let Some((flag, None)) = walked
                        .abandon
                        .map(|flag| (flag, lowering.builder.constant_value(flag)))
                    {
                        lowering.builder.output(layout.abandon_flag(), flag);
                    }
                    lowering.builder.output(layout.walked_value(), walked.value);
                    if abandon != Abandon::Always {
                        debug_assert_eq!(walked.lanes.len(), lanes);
                        for (index, lane) in walked.lanes.iter().enumerate() {
                            lowering
                                .builder
                                .output(layout.partials() + index, lane.node);
                            if layout.extended {
                                let slot = if entry == Entry::Direction {
                                    layout.direction_exponent()
                                } else {
                                    layout.partial_exponent(index)
                                };
                                let exponent = lowering.exponent(*lane);
                                lowering.builder.output(slot, exponent);
                            }
                        }
                    }
                    abandon
                }
                Err(Abandoned) => Abandon::Always,
            };
            match entry {
                Entry::Direction => layout.direction_abandon = abandon,
                Entry::Value
                | Entry::Linearize
                | Entry::Physical
                | Entry::Rounding
                | Entry::Jets
                | Entry::Taylor => layout.abandon = abandon,
            }
        }
        layout.environment |= lowering.environment;
        kernels[entry as usize] = Some(lowering.finish()?);
    }

    for entry in Entry::ALL {
        if let Some(kernel) = &kernels[entry as usize] {
            layout.scratch[entry as usize] = kernel
                .variable_count()
                .saturating_sub(layout.variables(entry));
        }
    }
    Ok(Lowered {
        kernels,
        pool: pool.values,
        knots: knots.tables,
        layout,
        sdt,
    })
}

/// The lookup tables of `source` in the order the bytecode compiler stores
/// them: after its input's, in post-order over every operand.
fn table_order(source: &Expr) -> Vec<&LookupTable> {
    fn visit<'a>(expr: &'a Expr, tables: &mut Vec<&'a LookupTable>) {
        match expr {
            Expr::LookupTable { input, table } => {
                visit(input, tables);
                tables.push(table);
            }
            Expr::Binary { left, right, .. } => {
                visit(left, tables);
                visit(right, tables);
            }
            Expr::Unary { operand, .. } => visit(operand, tables),
            Expr::Function { args, .. } => args.iter().for_each(|arg| visit(arg, tables)),
            Expr::Const(_)
            | Expr::NodeVoltage(_)
            | Expr::BranchCurrent(_)
            | Expr::StringLiteral(_)
            | Expr::Time
            | Expr::Frequency
            | Expr::Temperature
            | Expr::ThermalVoltage
            | Expr::Gmin => {}
        }
    }
    let mut tables = Vec::new();
    visit(source, &mut tables);
    tables
}

/// The literals of one expression, each value once.
#[derive(Default)]
struct Pool {
    slots: FxHashMap<u64, usize>,
    values: Vec<f64>,
}

impl Pool {
    fn slot(&mut self, value: f64) -> usize {
        *self.slots.entry(value.to_bits()).or_insert_with(|| {
            self.values.push(value);
            self.values.len() - 1
        })
    }
}

/// The inline tables of literal knots of one expression, each once.
#[derive(Default)]
struct KnotPool {
    indices: FxHashMap<Box<[u64]>, usize>,
    tables: Vec<KnotTable>,
}

impl KnotPool {
    fn index(&mut self, knots: &[f64]) -> usize {
        let key = knots
            .iter()
            .map(|knot| knot.to_bits())
            .collect::<Box<[u64]>>();
        *self.indices.entry(key).or_insert_with(|| {
            self.tables.push(KnotTable::new(knots));
            self.tables.len() - 1
        })
    }
}

/// A derivative: the kernel value holding it, and whether that value is
/// certainly ±0 or NaN, where the extended-range arithmetic is the plain one.
#[derive(Clone, Copy, Debug)]
struct Lane {
    node: Node,
    /// Its exponent, in a kernel of the extended range; `None` where that is
    /// certainly zero, as it is throughout the ordinary range.
    exponent: Option<Node>,
    zero: bool,
}

/// What the derivative evaluator computes at one subexpression.
struct Walked {
    value: Node,
    /// 1 where the evaluator abandons, 0 elsewhere; `None` where it never
    /// does.
    abandon: Option<Node>,
    lanes: Vec<Lane>,
}

/// The evaluator abandons the derivative whatever the inputs.
struct Abandoned;

/// What a kernel's derivatives are taken toward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    /// Every node and branch input, one derivative each.
    Newton,
    /// The direction the caller writes, one rate per node input.
    Direction,
    /// The input of this lane, the node inputs first, as a physical event
    /// coordinate: Newton's rules but for the power of a variable base.
    Physical(usize),
    /// Time, by the rules that keep a displacement current physical.
    Time,
}

type Walk = Result<Walked, Abandoned>;

struct Lowering<'a> {
    builder: KernelBuilder,
    program: &'a CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    pool: &'a mut Pool,
    knots: &'a mut KnotPool,
    /// The values known when the kernel is built: literals, and their
    /// negations.
    literals: FxHashMap<Node, f64>,
    layout: Layout,
    tables: &'a [&'a LookupTable],
    /// The `sdt` occurrences lowered so far.
    sdt: Vec<usize>,
    /// The context variables read so far, as [`Layout::environment`].
    environment: u8,
    family: Family,
}

impl<'a> Lowering<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        program: &'a CompiledExpr,
        dialect: ExpressionDialect,
        domain: LogarithmDomain,
        pool: &'a mut Pool,
        knots: &'a mut KnotPool,
        layout: Layout,
        tables: &'a [&'a LookupTable],
        family: Family,
    ) -> Self {
        Self {
            builder: KernelBuilder::new(),
            program,
            dialect,
            domain,
            pool,
            knots,
            literals: FxHashMap::default(),
            layout,
            tables,
            sdt: Vec::new(),
            environment: 0,
            family,
        }
    }

    fn finish(self) -> Result<Kernel, Unsupported> {
        self.builder
            .finish()
            .map_err(|error| Unsupported(format!("the kernel did not build: {error}")))
    }

    // ---- leaves ----

    fn constant(&mut self, value: f64) -> Node {
        self.builder.constant(value)
    }

    fn literal(&mut self, value: f64) -> Node {
        let slot = self.pool.slot(value);
        let node = self.builder.input(Input::Parameter(slot));
        self.literals.insert(node, value);
        node
    }

    /// A table function of `x` (and `dx`) over `knots`: against an inline
    /// table of the instance's where every knot is a literal, otherwise with
    /// the knots as operands.
    fn table_call(
        &mut self,
        function: TableFunction,
        leading: &[Node],
        knots: &[Node],
    ) -> Result<Node, Unsupported> {
        let literal = knots
            .iter()
            .map(|knot| self.literals.get(knot).copied())
            .collect::<Option<Vec<f64>>>();
        let mut operands = Vec::with_capacity(leading.len() + knots.len() + 1);
        match literal {
            Some(values) => {
                let index = self.knots.index(&values);
                operands.push(self.constant(index as f64));
                operands.extend_from_slice(leading);
                self.call(SpiceFunction::Table(function, Knots::Instance), &operands)
            }
            None => {
                operands.extend_from_slice(leading);
                operands.extend_from_slice(knots);
                self.call(SpiceFunction::Table(function, Knots::Operands), &operands)
            }
        }
    }

    fn variable(&mut self, slot: usize) -> Node {
        if slot < variable::SDT {
            self.environment |= 1 << slot;
        }
        self.builder.input(Input::Variable(slot))
    }

    fn call(&mut self, function: SpiceFunction, operands: &[Node]) -> Result<Node, Unsupported> {
        let call = SpiceCall::new(function, operands.len()).ok_or_else(|| {
            Unsupported(format!(
                "{function:?} of {} operands has no compiled form",
                operands.len()
            ))
        })?;
        Ok(self.builder.call(call, operands))
    }

    fn compare(&mut self, comparison: Comparison, a: Node, b: Node) -> Node {
        self.builder.compare(comparison, a, b)
    }

    fn compare_constant(&mut self, comparison: Comparison, a: Node, b: f64) -> Node {
        let b = self.constant(b);
        self.compare(comparison, a, b)
    }

    fn select_constants(&mut self, condition: Node, then: f64, otherwise: f64) -> Node {
        let then = self.constant(then);
        let otherwise = self.constant(otherwise);
        self.builder.select(condition, then, otherwise)
    }

    // ---- the shared table ----

    /// `op` of `args`, inlined where an exact IEEE sequence exists.
    fn op(&mut self, op: SpiceOp, args: &[Node]) -> Node {
        use Comparison::{Equal, Greater, GreaterEqual, Less, LessEqual, NotEqual};
        let a = args[0];
        let b = || args[1];
        match op {
            SpiceOp::Negate => {
                let negated = self.builder.negate(a);
                if let Some(value) = self.literals.get(&a).copied() {
                    self.literals.insert(negated, -value);
                }
                negated
            }
            SpiceOp::Not => self.compare_constant(Equal, a, 0.0),
            SpiceOp::Abs => self.builder.abs(a),
            SpiceOp::Sqr => self.builder.multiply(a, a),
            SpiceOp::Sign => self.ordered_sign(a),
            SpiceOp::Stp => self.compare_constant(Greater, a, EXPR_ZERO_TOLERANCE),
            SpiceOp::Ustep => {
                let below = self.compare_constant(Less, a, 0.0);
                let at = self.select_constants(below, 0.0, 0.5);
                let above = self.compare_constant(Greater, a, 0.0);
                let one = self.constant(1.0);
                self.builder.select(above, one, at)
            }
            SpiceOp::U2 => {
                let above = self.compare_constant(Greater, a, 1.0);
                let one = self.constant(1.0);
                let upper = self.builder.select(above, one, a);
                let below = self.compare_constant(Less, a, 0.0);
                let zero = self.constant(0.0);
                self.builder.select(below, zero, upper)
            }
            SpiceOp::Eq0 => {
                let magnitude = self.builder.abs(a);
                self.compare_constant(Less, magnitude, EXPR_ZERO_TOLERANCE)
            }
            SpiceOp::Ne0 => {
                let magnitude = self.builder.abs(a);
                self.compare_constant(GreaterEqual, magnitude, EXPR_ZERO_TOLERANCE)
            }
            SpiceOp::Gt0 => self.compare_constant(Greater, a, 0.0),
            SpiceOp::Lt0 => self.compare_constant(Less, a, 0.0),
            SpiceOp::Ge0 => self.compare_constant(GreaterEqual, a, 0.0),
            SpiceOp::Le0 => self.compare_constant(LessEqual, a, 0.0),
            SpiceOp::Add => self.builder.add(a, b()),
            SpiceOp::Subtract => self.builder.subtract(a, b()),
            SpiceOp::Multiply => self.builder.multiply(a, b()),
            SpiceOp::Divide => {
                let quotient = self.builder.divide(a, b());
                let defined = self.compare_constant(NotEqual, b(), 0.0);
                let zero = self.constant(0.0);
                self.builder.select(defined, quotient, zero)
            }
            SpiceOp::Less => self.compare(Less, a, b()),
            SpiceOp::LessEqual => self.compare(LessEqual, a, b()),
            SpiceOp::Greater => self.compare(Greater, a, b()),
            SpiceOp::GreaterEqual => self.compare(GreaterEqual, a, b()),
            SpiceOp::Equal | SpiceOp::NotEqual => {
                let difference = self.builder.subtract(a, b());
                let magnitude = self.builder.abs(difference);
                let comparison = if op == SpiceOp::Equal {
                    Less
                } else {
                    GreaterEqual
                };
                self.compare_constant(comparison, magnitude, EXPR_ZERO_TOLERANCE)
            }
            SpiceOp::And => {
                let left = self.compare_constant(NotEqual, a, 0.0);
                let right = self.compare_constant(NotEqual, b(), 0.0);
                let zero = self.constant(0.0);
                self.builder.select(left, right, zero)
            }
            SpiceOp::Or => {
                let left = self.compare_constant(NotEqual, a, 0.0);
                let right = self.compare_constant(NotEqual, b(), 0.0);
                let one = self.constant(1.0);
                self.builder.select(left, one, right)
            }
            SpiceOp::HspiceSign => {
                let magnitude = self.builder.abs(a);
                let sign = self.ordered_sign(b());
                self.builder.multiply(magnitude, sign)
            }
            _ => self.builder.call(SpiceCall::op(op), args),
        }
    }

    /// 1 above zero, -1 below it, 0 at either zero and at NaN.
    fn ordered_sign(&mut self, a: Node) -> Node {
        let below = self.compare_constant(Comparison::Less, a, 0.0);
        let negative = self.select_constants(below, -1.0, 0.0);
        let above = self.compare_constant(Comparison::Greater, a, 0.0);
        let one = self.constant(1.0);
        self.builder.select(above, one, negative)
    }

    fn op_of(&mut self, op: SpiceOp, args: &[Node]) -> Node {
        debug_assert_eq!(args.len(), op.arity());
        self.op(op, args)
    }

    // ---- the VM ----

    /// The shared table's operation `instruction` applies to the operands
    /// atop the VM's stack, as many as its arity; `None` for an instruction
    /// of another kind.
    fn instruction_op(&self, instruction: &Instruction) -> Option<SpiceOp> {
        Some(match instruction {
            Instruction::Add => SpiceOp::Add,
            Instruction::Sub => SpiceOp::Subtract,
            Instruction::Mul => SpiceOp::Multiply,
            Instruction::Div => SpiceOp::Divide,
            Instruction::Pow | Instruction::FunctionPow => SpiceOp::Pow,
            Instruction::Lt => SpiceOp::Less,
            Instruction::Le => SpiceOp::LessEqual,
            Instruction::Gt => SpiceOp::Greater,
            Instruction::Ge => SpiceOp::GreaterEqual,
            Instruction::Eq => SpiceOp::Equal,
            Instruction::Ne => SpiceOp::NotEqual,
            Instruction::And => SpiceOp::And,
            Instruction::Or => SpiceOp::Or,
            Instruction::Neg => SpiceOp::Negate,
            Instruction::Not => SpiceOp::Not,
            Instruction::Abs => SpiceOp::Abs,
            Instruction::Sqrt => SpiceOp::Sqrt,
            Instruction::Exp => SpiceOp::Exp,
            Instruction::Log => self.log_op(),
            Instruction::Ln => self.ln_op(),
            Instruction::Log10 => self.log10_op(),
            Instruction::Sin => SpiceOp::Sin,
            Instruction::Cos => SpiceOp::Cos,
            Instruction::Tan => SpiceOp::Tan,
            Instruction::Asin => SpiceOp::Asin,
            Instruction::Acos => SpiceOp::Acos,
            Instruction::Atan => SpiceOp::Atan,
            Instruction::Atan2 => SpiceOp::Atan2,
            Instruction::Sinh => SpiceOp::Sinh,
            Instruction::Cosh => SpiceOp::Cosh,
            Instruction::Tanh => SpiceOp::tanh(self.dialect),
            Instruction::Asinh => SpiceOp::Asinh,
            Instruction::Acosh => SpiceOp::Acosh,
            Instruction::Atanh => SpiceOp::atanh(self.dialect),
            Instruction::Trunc => SpiceOp::Trunc,
            Instruction::Floor => SpiceOp::Floor,
            Instruction::Ceil => SpiceOp::Ceil,
            Instruction::Round => SpiceOp::Round,
            Instruction::Sqr => SpiceOp::Sqr,
            Instruction::Sign => SpiceOp::Sign,
            Instruction::HspiceSign => SpiceOp::HspiceSign,
            Instruction::Uramp => SpiceOp::Uramp,
            Instruction::Stp => SpiceOp::Stp,
            Instruction::Ustep => SpiceOp::Ustep,
            Instruction::U2 => SpiceOp::U2,
            Instruction::Eq0 => SpiceOp::Eq0,
            Instruction::Ne0 => SpiceOp::Ne0,
            Instruction::Gt0 => SpiceOp::Gt0,
            Instruction::Lt0 => SpiceOp::Lt0,
            Instruction::Ge0 => SpiceOp::Ge0,
            Instruction::Le0 => SpiceOp::Le0,
            Instruction::Pwr => SpiceOp::pwr(self.dialect),
            Instruction::Pwrs => SpiceOp::Pwrs,
            Instruction::Mod => SpiceOp::Modulo,
            Instruction::PushConst(_)
            | Instruction::PushTime
            | Instruction::Dup
            | Instruction::PushFreq
            | Instruction::PushTemperature
            | Instruction::PushThermalVoltage
            | Instruction::PushGmin
            | Instruction::LoadVoltage(_)
            | Instruction::LoadCurrent(_)
            | Instruction::Min(_)
            | Instruction::Max(_)
            | Instruction::Table(_)
            | Instruction::Pwl(_)
            | Instruction::LookupTable(_)
            | Instruction::SpicePulse(_)
            | Instruction::SpiceSin(_)
            | Instruction::SpiceExp(_)
            | Instruction::SpiceSffm(_)
            | Instruction::SeededRandom(..)
            | Instruction::Sdt(_)
            | Instruction::Wrap
            | Instruction::Limit(_)
            | Instruction::IfElse => return None,
        })
    }

    /// The VM's raw value, and the `sdt` trial outputs it leaves.
    fn vm(&mut self) -> Result<Node, Unsupported> {
        let program = self.program;
        let mut stack: Vec<Node> = Vec::new();
        for (index, instruction) in program.instructions.iter().enumerate() {
            if let Some(op) = self.instruction_op(instruction) {
                if op.arity() == 1 {
                    self.vm_unary(&mut stack, op);
                } else {
                    self.vm_binary(&mut stack, op);
                }
                continue;
            }
            match instruction {
                Instruction::PushConst(value) => {
                    let node = if program.small_signal_constants.contains(&index) {
                        self.variable(variable::SMALL_SIGNAL)
                    } else {
                        self.literal(*value)
                    };
                    stack.push(node);
                }
                Instruction::PushTime => stack.push(self.variable(variable::TIME)),
                Instruction::Dup => {
                    let top = match stack.last() {
                        Some(top) => *top,
                        None => self.constant(0.0),
                    };
                    stack.push(top);
                }
                Instruction::PushFreq => stack.push(self.variable(variable::FREQUENCY)),
                Instruction::PushTemperature => stack.push(self.variable(variable::TEMPERATURE)),
                Instruction::PushThermalVoltage => {
                    stack.push(self.variable(variable::THERMAL_VOLTAGE))
                }
                Instruction::PushGmin => stack.push(self.variable(variable::GMIN)),
                Instruction::LoadVoltage(index) => {
                    stack.push(self.builder.input(Input::Node(*index)))
                }
                Instruction::LoadCurrent(index) => {
                    stack.push(self.builder.input(Input::Branch(*index)))
                }
                Instruction::Min(count) => self.vm_reduce(&mut stack, *count, SpiceOp::Min),
                Instruction::Max(count) => self.vm_reduce(&mut stack, *count, SpiceOp::Max),
                Instruction::Table(count) | Instruction::Pwl(count) => {
                    if *count >= 3 && stack.len() >= *count {
                        let start = stack.len() - count;
                        let function = if matches!(instruction, Instruction::Table(_)) {
                            TableFunction::Table
                        } else {
                            TableFunction::Pwl
                        };
                        let args = stack.split_off(start);
                        let result = self.table_call(function, &args[..1], &args[1..])?;
                        stack.push(result);
                    }
                }
                Instruction::LookupTable(table) => {
                    if let Some(x) = stack.pop() {
                        let result = if *table < self.program.lookup_tables.len() {
                            self.lookup(LookupKind::Value, *table, x)?
                        } else {
                            self.constant(0.0)
                        };
                        stack.push(result);
                    }
                }
                Instruction::SpicePulse(count)
                | Instruction::SpiceSin(count)
                | Instruction::SpiceExp(count)
                | Instruction::SpiceSffm(count) => {
                    if stack.len() >= *count {
                        let waveform = match instruction {
                            Instruction::SpicePulse(_) => SpiceWaveform::Pulse,
                            Instruction::SpiceSin(_) => SpiceWaveform::Sin,
                            Instruction::SpiceExp(_) => SpiceWaveform::Exp,
                            _ => SpiceWaveform::Sffm,
                        };
                        let start = stack.len() - count;
                        let mut operands = stack.split_off(start);
                        // A count the waveform does not take reads 0, as in
                        // the virtual machine.
                        let result = if waveform.accepts(*count) {
                            operands.push(self.variable(variable::TIME));
                            self.call(SpiceFunction::Waveform(waveform), &operands)?
                        } else {
                            self.constant(0.0)
                        };
                        stack.push(result);
                    }
                }
                Instruction::SeededRandom(function, count) => {
                    let seed = if *count == 2 {
                        match stack.pop() {
                            Some(seed) => seed,
                            None => self.constant(DEFAULT_RANDOM_SEED),
                        }
                    } else {
                        self.constant(DEFAULT_RANDOM_SEED)
                    };
                    let x = match stack.pop() {
                        Some(x) => x,
                        None => self.constant(0.0),
                    };
                    let op = random_op(*function);
                    let result = self.op_of(op, &[x, seed]);
                    stack.push(result);
                }
                Instruction::Sdt(index) => {
                    let input = match stack.pop() {
                        Some(input) => input,
                        None => self.constant(0.0),
                    };
                    let integral = self.sdt(*index, input);
                    stack.push(integral);
                }
                Instruction::Wrap => {
                    if stack.len() >= 2 {
                        let modulus = stack.pop().expect("two operands");
                        let value = stack.pop().expect("two operands");
                        let phase = self.wrap(value, modulus);
                        stack.push(phase);
                    }
                }
                Instruction::Limit(count) => match count {
                    2 if stack.len() >= 2 => {
                        let start = stack.len() - 2;
                        let nominal = stack[start];
                        stack.truncate(start);
                        stack.push(nominal);
                    }
                    3 if stack.len() >= 3 => {
                        let upper = stack.pop().expect("three operands");
                        let lower = stack.pop().expect("three operands");
                        let x = stack.pop().expect("three operands");
                        let op = SpiceOp::limit(self.dialect);
                        let result = self.op_of(op, &[x, lower, upper]);
                        stack.push(result);
                    }
                    _ => {}
                },
                Instruction::IfElse => {
                    if stack.len() >= 3 {
                        let otherwise = stack.pop().expect("three operands");
                        let then = stack.pop().expect("three operands");
                        let condition = stack.pop().expect("three operands");
                        stack.push(self.builder.select(condition, then, otherwise));
                    }
                }
                _ => unreachable!("an operation of the table is applied above"),
            }
        }
        Ok(match stack.pop() {
            Some(value) => value,
            None => self.constant(0.0),
        })
    }

    /// The time-derivative kernel: a jet call per instruction, in program
    /// order, each handed the status the last returned, then the VM's value.
    /// A call names the instructions whose jets it reads by their places; a
    /// leaf's value goes over as it is, a literal or a context variable.
    fn jets(&mut self) -> Result<(Node, Node), Unsupported> {
        let program = self.program;
        let refused = || Unsupported("time derivatives of a construct they refuse".into());
        if self.layout.nodes != 0 || self.layout.branches != 0 || self.layout.sdt != 0 {
            return Err(refused());
        }
        let unused = self.constant(-1.0);
        let mut status = self.constant(0.0);
        let mut stack: Vec<usize> = Vec::new();
        for (index, instruction) in program.instructions.iter().enumerate() {
            let leaf = match instruction {
                Instruction::PushConst(value) => {
                    Some(if program.small_signal_constants.contains(&index) {
                        self.variable(variable::SMALL_SIGNAL)
                    } else {
                        self.literal(*value)
                    })
                }
                Instruction::PushFreq => Some(self.variable(variable::FREQUENCY)),
                Instruction::PushTemperature => Some(self.variable(variable::TEMPERATURE)),
                Instruction::PushThermalVoltage => Some(self.variable(variable::THERMAL_VOLTAGE)),
                Instruction::PushGmin => Some(self.variable(variable::GMIN)),
                _ => None,
            };
            let (op, a, b) = match (leaf, instruction) {
                (Some(value), _) => (JetOp::Constant, value, unused),
                (None, Instruction::PushTime) => {
                    (JetOp::Time, self.variable(variable::TIME), unused)
                }
                (None, Instruction::Dup) => {
                    let top = *stack.last().ok_or_else(refused)?;
                    (JetOp::Copy, self.constant(top as f64), unused)
                }
                (None, Instruction::Min(count) | Instruction::Max(count)) => {
                    // A fold of steps, each under this step's number: the
                    // first over the first two arguments, each later one
                    // over the fold so far and the next argument. A lone
                    // argument is one step over it twice, which no fold of
                    // two arguments is.
                    let op = if matches!(instruction, Instruction::Min(_)) {
                        JetOp::Min
                    } else {
                        JetOp::Max
                    };
                    let start = stack.len().checked_sub(*count).ok_or_else(refused)?;
                    let arguments = stack.split_off(start);
                    let (&first, rest) = arguments.split_first().ok_or_else(refused)?;
                    let step = self.constant(index as f64);
                    if rest.is_empty() {
                        let a = self.constant(first as f64);
                        status = self.call(SpiceFunction::Jet(op), &[status, step, a, a])?;
                        stack.push(index);
                        continue;
                    }
                    let mut fold = first;
                    for &argument in rest {
                        let a = self.constant(fold as f64);
                        let b = self.constant(argument as f64);
                        status = self.call(SpiceFunction::Jet(op), &[status, step, a, b])?;
                        fold = index;
                    }
                    stack.push(fold);
                    continue;
                }
                (None, _) => {
                    let op = TimeDerivatives::step(instruction).ok_or_else(refused)?;
                    let b = if op.arity() == 2 {
                        let b = stack.pop().ok_or_else(refused)?;
                        self.constant(b as f64)
                    } else {
                        unused
                    };
                    let a = stack.pop().ok_or_else(refused)?;
                    (op, self.constant(a as f64), b)
                }
            };
            let step = self.constant(index as f64);
            status = self.call(SpiceFunction::Jet(op), &[status, step, a, b])?;
            stack.push(index);
        }
        if stack.len() != 1 {
            return Err(refused());
        }
        let value = self.vm()?;
        Ok((status, value))
    }

    fn vm_unary(&mut self, stack: &mut [Node], op: SpiceOp) {
        if let Some(top) = stack.last_mut() {
            let a = *top;
            *top = self.op_of(op, &[a]);
        }
    }

    fn vm_binary(&mut self, stack: &mut Vec<Node>, op: SpiceOp) {
        if stack.len() >= 2 {
            let b = stack.pop().expect("two operands");
            let a = stack.pop().expect("two operands");
            let result = self.op_of(op, &[a, b]);
            stack.push(result);
        }
    }

    fn vm_reduce(&mut self, stack: &mut Vec<Node>, count: usize, op: SpiceOp) {
        if count == 0 || stack.len() < count {
            return;
        }
        let start = stack.len() - count;
        let operands = stack.split_off(start);
        let mut result = operands[0];
        for operand in &operands[1..] {
            result = self.op_of(op, &[result, *operand]);
        }
        stack.push(result);
    }

    /// The VM's raw value and its running rounding-error bound, carried
    /// together instruction by instruction as the VM's own walk carries
    /// them: every input exact, each operation's bound by
    /// [`Self::rounding`], no bound past a table, a waveform or seeded noise,
    /// and none at all for bytecode that walk finds malformed. It leaves no
    /// `sdt` trial state.
    fn vm_bounded(&mut self) -> Result<(Node, Node), Unsupported> {
        let program = self.program;
        let exact = self.constant(0.0);
        let unbounded = self.constant(f64::INFINITY);
        let mut stack: Vec<(Node, Node)> = Vec::new();
        // An operand missing, or a count no instruction takes.
        let mut malformed = false;
        for (index, instruction) in program.instructions.iter().enumerate() {
            if let Some(op) = self.instruction_op(instruction) {
                match stack.len().checked_sub(op.arity()) {
                    Some(start) => {
                        let operands = stack.split_off(start);
                        let result = self.bounded_op(op, &operands);
                        stack.push(result);
                    }
                    None => malformed = true,
                }
                continue;
            }
            match instruction {
                Instruction::PushConst(value) => {
                    let node = if program.small_signal_constants.contains(&index) {
                        self.variable(variable::SMALL_SIGNAL)
                    } else {
                        self.literal(*value)
                    };
                    stack.push((node, exact));
                }
                Instruction::PushTime => stack.push((self.variable(variable::TIME), exact)),
                Instruction::Dup => {
                    let top = stack.last().copied().unwrap_or((exact, exact));
                    stack.push(top);
                }
                Instruction::PushFreq => stack.push((self.variable(variable::FREQUENCY), exact)),
                Instruction::PushTemperature => {
                    stack.push((self.variable(variable::TEMPERATURE), exact))
                }
                Instruction::PushThermalVoltage => {
                    stack.push((self.variable(variable::THERMAL_VOLTAGE), exact))
                }
                Instruction::PushGmin => stack.push((self.variable(variable::GMIN), exact)),
                Instruction::LoadVoltage(index) => {
                    stack.push((self.builder.input(Input::Node(*index)), exact))
                }
                Instruction::LoadCurrent(index) => {
                    stack.push((self.builder.input(Input::Branch(*index)), exact))
                }
                Instruction::Min(count) | Instruction::Max(count) => {
                    let op = if matches!(instruction, Instruction::Min(_)) {
                        SpiceOp::Min
                    } else {
                        SpiceOp::Max
                    };
                    match stack.len().checked_sub(*count) {
                        Some(start) if *count > 0 => {
                            let operands = stack.split_off(start);
                            let mut result = operands[0];
                            for &operand in &operands[1..] {
                                result = self.bounded_op(op, &[result, operand]);
                            }
                            stack.push(result);
                        }
                        _ => malformed = true,
                    }
                }
                Instruction::Table(count) | Instruction::Pwl(count) => {
                    match stack.len().checked_sub(*count) {
                        Some(start) if *count >= 3 => {
                            let function = if matches!(instruction, Instruction::Table(_)) {
                                TableFunction::Table
                            } else {
                                TableFunction::Pwl
                            };
                            let args = stack
                                .split_off(start)
                                .into_iter()
                                .map(|(value, _)| value)
                                .collect::<Vec<_>>();
                            let result = self.table_call(function, &args[..1], &args[1..])?;
                            stack.push((result, unbounded));
                        }
                        _ => malformed = true,
                    }
                }
                Instruction::LookupTable(table) => match stack.pop() {
                    Some((x, _)) => {
                        let result = if *table < self.program.lookup_tables.len() {
                            self.lookup(LookupKind::Value, *table, x)?
                        } else {
                            self.constant(0.0)
                        };
                        stack.push((result, unbounded));
                    }
                    None => malformed = true,
                },
                Instruction::SpicePulse(count)
                | Instruction::SpiceSin(count)
                | Instruction::SpiceExp(count)
                | Instruction::SpiceSffm(count) => match stack.len().checked_sub(*count) {
                    Some(start) => {
                        let waveform = match instruction {
                            Instruction::SpicePulse(_) => SpiceWaveform::Pulse,
                            Instruction::SpiceSin(_) => SpiceWaveform::Sin,
                            Instruction::SpiceExp(_) => SpiceWaveform::Exp,
                            _ => SpiceWaveform::Sffm,
                        };
                        let mut operands = stack
                            .split_off(start)
                            .into_iter()
                            .map(|(value, _)| value)
                            .collect::<Vec<_>>();
                        let result = if waveform.accepts(*count) {
                            operands.push(self.variable(variable::TIME));
                            self.call(SpiceFunction::Waveform(waveform), &operands)?
                        } else {
                            self.constant(0.0)
                        };
                        stack.push((result, unbounded));
                    }
                    None => malformed = true,
                },
                Instruction::SeededRandom(function, count) => {
                    // The VM's walk reads one or two operands, the seed last.
                    match stack.len().checked_sub(*count) {
                        Some(start) if matches!(count, 1 | 2) => {
                            let operands = stack.split_off(start);
                            let seed = match operands.get(1) {
                                Some(&(seed, _)) => seed,
                                None => self.constant(DEFAULT_RANDOM_SEED),
                            };
                            let result = self.op_of(random_op(*function), &[operands[0].0, seed]);
                            stack.push((result, unbounded));
                        }
                        _ => malformed = true,
                    }
                }
                Instruction::Sdt(index) => match stack.pop() {
                    Some((input, input_bound)) => {
                        let (integral, accepted_input, step) = self.sdt_step(*index, input);
                        let bound = self.call(
                            SpiceFunction::SdtRounding,
                            &[accepted_input, input, step, integral, input_bound],
                        )?;
                        stack.push((integral, bound));
                    }
                    None => malformed = true,
                },
                Instruction::Wrap => match stack.len().checked_sub(2) {
                    Some(start) => {
                        let operands = stack.split_off(start);
                        let result = self.bounded_wrap(operands[0], operands[1]);
                        stack.push(result);
                    }
                    None => malformed = true,
                },
                Instruction::Limit(count) => match (*count, stack.len()) {
                    (2, length) if length >= 2 => {
                        let nominal = stack[length - 2];
                        stack.truncate(length - 2);
                        stack.push(nominal);
                    }
                    (3, length) if length >= 3 => {
                        let operands = stack.split_off(length - 3);
                        let result = self.bounded_op(SpiceOp::limit(self.dialect), &operands);
                        stack.push(result);
                    }
                    _ => malformed = true,
                },
                Instruction::IfElse => match stack.len().checked_sub(3) {
                    Some(start) => {
                        let operands = stack.split_off(start);
                        let condition = operands[0].0;
                        let value = self.builder.select(condition, operands[1].0, operands[2].0);
                        let bound = self.builder.select(condition, operands[1].1, operands[2].1);
                        stack.push((value, bound));
                    }
                    None => malformed = true,
                },
                _ => unreachable!("an operation of the table is applied above"),
            }
        }
        let (value, bound) = stack.pop().unwrap_or_else(|| {
            malformed = true;
            (exact, exact)
        });
        Ok((value, if malformed { unbounded } else { bound }))
    }

    /// `op` of `operands`, each a value and its bound: the value as
    /// [`Self::op`] computes it, and its bound by [`Self::rounding`].
    fn bounded_op(&mut self, op: SpiceOp, operands: &[(Node, Node)]) -> (Node, Node) {
        let mut values = [operands[0].0; 3];
        let mut bounds = [operands[0].1; 3];
        for (index, &(value, bound)) in operands.iter().enumerate() {
            values[index] = value;
            bounds[index] = bound;
        }
        let arity = operands.len();
        let value = self.op_of(op, &values[..arity]);
        let bound = self.rounding(op, &values[..arity], value, &bounds[..arity]);
        (value, bound)
    }

    /// The running rounding-error bound of `value`, which `op` returned at
    /// `args`, whose bounds are `bounds`, by the shared rule the VM's walk
    /// applies: inlined where the rule is the operand's bound, zero, or one
    /// fixed IEEE sequence, and called otherwise.
    fn rounding(&mut self, op: SpiceOp, args: &[Node], value: Node, bounds: &[Node]) -> Node {
        match op {
            SpiceOp::Negate | SpiceOp::Abs => bounds[0],
            // Piecewise constant: rounding moves the value only across a
            // branch, which no bound describes.
            SpiceOp::Not
            | SpiceOp::Trunc
            | SpiceOp::Floor
            | SpiceOp::Ceil
            | SpiceOp::Round
            | SpiceOp::Sign
            | SpiceOp::Stp
            | SpiceOp::Ustep
            | SpiceOp::Eq0
            | SpiceOp::Ne0
            | SpiceOp::Gt0
            | SpiceOp::Lt0
            | SpiceOp::Ge0
            | SpiceOp::Le0
            | SpiceOp::Less
            | SpiceOp::LessEqual
            | SpiceOp::Greater
            | SpiceOp::GreaterEqual
            | SpiceOp::Equal
            | SpiceOp::NotEqual
            | SpiceOp::And
            | SpiceOp::Or => self.constant(0.0),
            // (mu_a + mu_b) + |r|
            SpiceOp::Add | SpiceOp::Subtract => {
                let carried = self.builder.add(bounds[0], bounds[1]);
                let own = self.builder.abs(value);
                self.builder.add(carried, own)
            }
            // ((|b|·mu_a + |a|·mu_b) + |r|) + (u·mu_a)·mu_b
            SpiceOp::Multiply => {
                let b = self.builder.abs(args[1]);
                let left = self.builder.multiply(b, bounds[0]);
                let a = self.builder.abs(args[0]);
                let right = self.builder.multiply(a, bounds[1]);
                let carried = self.builder.add(left, right);
                let own = self.builder.abs(value);
                let first = self.builder.add(carried, own);
                let unit = self.constant(f64::EPSILON / 2.0);
                let scaled = self.builder.multiply(unit, bounds[0]);
                let cross = self.builder.multiply(scaled, bounds[1]);
                self.builder.add(first, cross)
            }
            _ => {
                let mut operands = Vec::with_capacity(2 * args.len() + 1);
                operands.extend_from_slice(args);
                operands.push(value);
                operands.extend_from_slice(bounds);
                let call = SpiceCall::new(SpiceFunction::Rounding(op), operands.len())
                    .expect("a bound reads its operation's operands, value and their bounds");
                self.builder.call(call, &operands)
            }
        }
    }

    /// The trapezoidal step of `sdt` occurrence `index` at `input`: its
    /// trial integral, the accepted input and the step.
    fn sdt_step(&mut self, index: usize, input: Node) -> (Node, Node, Node) {
        let base = variable::SDT + 3 * index;
        let accepted_time = self.variable(base);
        let accepted_input = self.variable(base + 1);
        let accepted_integral = self.variable(base + 2);
        let time = self.variable(variable::TIME);
        // dt = 0 at time 0, else max(time - accepted_time, 0).
        let elapsed = self.builder.subtract(time, accepted_time);
        let forward = self.compare_constant(Comparison::Greater, elapsed, 0.0);
        let zero = self.constant(0.0);
        let step = self.builder.select(forward, elapsed, zero);
        let at_origin = self.compare_constant(Comparison::Equal, time, 0.0);
        let step = self.builder.select(at_origin, zero, step);
        let sum = self.builder.add(accepted_input, input);
        let half = self.constant(0.5);
        let mean = self.builder.multiply(half, sum);
        let area = self.builder.multiply(mean, step);
        let integral = self.builder.add(accepted_integral, area);
        (integral, accepted_input, step)
    }

    /// [`Self::sdt_step`]'s trial integral, with the trial input and
    /// integral as outputs.
    fn sdt(&mut self, index: usize, input: Node) -> Node {
        let (integral, _, _) = self.sdt_step(index, input);
        let slot = self.layout.sdt_trial(index);
        if !self.sdt.contains(&index) {
            self.sdt.push(index);
        }
        self.builder.output(slot, input);
        self.builder.output(slot + 1, integral);
        integral
    }

    /// `value` in `[0, modulus)`, or `value` itself where `modulus` is not
    /// positive: [`crate::expr::wrap`], operation for operation.
    fn wrap(&mut self, value: Node, modulus: Node) -> Node {
        let remainder = self.op_of(SpiceOp::Modulo, &[value, modulus]);
        let negative = self.compare_constant(Comparison::Less, remainder, 0.0);
        let turned = self.builder.add(remainder, modulus);
        let phase = self.builder.select(negative, turned, remainder);
        // A remainder just below zero rounds up to the modulus itself.
        let full = self.compare(Comparison::GreaterEqual, phase, modulus);
        let zero = self.constant(0.0);
        let phase = self.builder.select(full, zero, phase);
        let wraps = self.compare_constant(Comparison::Greater, modulus, 0.0);
        self.builder.select(wraps, phase, value)
    }

    /// [`Self::wrap`] and its running rounding bound, as the VM's walk gives
    /// it: the remainder's, and the sum's where a turn is added.
    fn bounded_wrap(&mut self, value: (Node, Node), modulus: (Node, Node)) -> (Node, Node) {
        let phase = self.wrap(value.0, modulus.0);
        let (remainder, bound) = self.bounded_op(SpiceOp::Modulo, &[value, modulus]);
        let negative = self.compare_constant(Comparison::Less, remainder, 0.0);
        let turned = self.rounding(
            SpiceOp::Add,
            &[remainder, modulus.0],
            phase,
            &[bound, modulus.1],
        );
        let bound = self.builder.select(negative, turned, bound);
        let wraps = self.compare_constant(Comparison::Greater, modulus.0, 0.0);
        (phase, self.builder.select(wraps, bound, value.1))
    }

    fn log_op(&self) -> SpiceOp {
        if self.dialect == ExpressionDialect::Xyce {
            self.log10_op()
        } else {
            self.ln_op()
        }
    }

    fn ln_op(&self) -> SpiceOp {
        SpiceOp::ln(self.domain)
    }

    fn log10_op(&self) -> SpiceOp {
        SpiceOp::log10(self.domain)
    }

    fn lookup(&mut self, kind: LookupKind, table: usize, x: Node) -> Result<Node, Unsupported> {
        let xyce = self.dialect == ExpressionDialect::Xyce;
        let function = match (kind, xyce) {
            (LookupKind::Value, false) => LookupFunction::Value,
            (LookupKind::Value, true) => LookupFunction::ValueXyce,
            (LookupKind::Slope, false) => LookupFunction::Slope,
            (LookupKind::Slope, true) => LookupFunction::SlopeXyce,
        };
        let index = self.constant(table as f64);
        self.call(SpiceFunction::Lookup(function), &[index, x])
    }

    // ---- the derivative evaluator ----

    fn lanes(&self) -> usize {
        match self.family {
            Family::Newton => self.layout.nodes + self.layout.branches,
            Family::Direction | Family::Physical(_) | Family::Time => 1,
        }
    }

    fn zero_lanes(&mut self) -> Vec<Lane> {
        let zero = self.dconst(0.0);
        vec![zero; self.lanes()]
    }

    fn dconst(&mut self, value: f64) -> Lane {
        Lane {
            node: self.constant(value),
            exponent: None,
            zero: value == 0.0 || value.is_nan(),
        }
    }

    /// A value read as a derivative operand.
    fn dvalue(&self, node: Node) -> Lane {
        Lane {
            node,
            exponent: None,
            zero: self
                .builder
                .constant_value(node)
                .is_some_and(|value| value == 0.0 || value.is_nan()),
        }
    }

    fn dneg(&mut self, a: Lane) -> Lane {
        Lane {
            node: self.builder.negate(a.node),
            ..a
        }
    }

    /// The exponent `lane` carries.
    fn exponent(&mut self, lane: Lane) -> Node {
        match lane.exponent {
            Some(exponent) => exponent,
            None => self.constant(0.0),
        }
    }

    /// The derivative whose two parts `function` returns at `operands`.
    fn extended(&mut self, function: impl Fn(Part) -> ExtendedFunction, operands: &[Node]) -> Lane {
        let [node, exponent] = Part::ALL.map(|part| {
            let call = SpiceCall::new(SpiceFunction::Extended(function(part)), operands.len())
                .expect("an extended function takes its operands");
            self.builder.call(call, operands)
        });
        Lane {
            node,
            exponent: Some(exponent),
            zero: false,
        }
    }

    /// 1 where `a` and `b` stand in `comparison`, by the derivatives' own
    /// order, else 0.
    fn dcompare(&mut self, comparison: Comparison, a: Lane, b: Lane) -> Node {
        if a.exponent.is_none() && b.exponent.is_none() {
            return self.compare(comparison, a.node, b.node);
        }
        let function = match comparison {
            Comparison::Less => ExtendedFunction::Less,
            Comparison::Greater => ExtendedFunction::Greater,
            Comparison::Equal => ExtendedFunction::Equal,
            _ => unreachable!("no rule orders derivatives any other way"),
        };
        let operands = [a.node, self.exponent(a), b.node, self.exponent(b)];
        let call = SpiceCall::new(SpiceFunction::Extended(function), operands.len())
            .expect("an order takes two derivatives");
        self.builder.call(call, &operands)
    }

    /// `a op b` in the derivative's extended-range arithmetic.
    fn scaled(&mut self, op: ScaledOp, a: Lane, b: Lane) -> Lane {
        // A sum with a zero keeps the other's exponent; a product, or a
        // quotient, of one has none.
        let plain = op != ScaledOp::Add || a.exponent.is_none() && b.exponent.is_none();
        if (a.zero || b.zero) && plain {
            // An operand that is ±0 or NaN keeps the arithmetic on its plain
            // path, which never leaves the ordinary doubles.
            let node = match op {
                ScaledOp::Add => self.builder.add(a.node, b.node),
                ScaledOp::Mul => self.builder.multiply(a.node, b.node),
                ScaledOp::Div => self.builder.divide(a.node, b.node),
            };
            let zero = match op {
                ScaledOp::Add => a.zero && b.zero,
                ScaledOp::Mul => true,
                ScaledOp::Div => a.zero,
            };
            return Lane {
                node,
                exponent: None,
                zero,
            };
        }
        if self.layout.extended {
            let operands = [a.node, self.exponent(a), b.node, self.exponent(b)];
            return self.extended(|part| ExtendedFunction::Scaled(op, part), &operands);
        }
        let node = self.builder.call(SpiceCall::scaled(op), &[a.node, b.node]);
        self.dvalue(node)
    }

    fn dadd(&mut self, a: Lane, b: Lane) -> Lane {
        self.scaled(ScaledOp::Add, a, b)
    }

    fn dsub(&mut self, a: Lane, b: Lane) -> Lane {
        let b = self.dneg(b);
        self.dadd(a, b)
    }

    /// `d * v`, and so `v * d`.
    fn dmul(&mut self, d: Lane, v: Node) -> Lane {
        let v = self.dvalue(v);
        self.scaled(ScaledOp::Mul, d, v)
    }

    fn dmul_constant(&mut self, d: Lane, v: f64) -> Lane {
        let v = self.constant(v);
        self.dmul(d, v)
    }

    fn ddiv(&mut self, d: Lane, v: Node) -> Lane {
        let v = self.dvalue(v);
        self.scaled(ScaledOp::Div, d, v)
    }

    fn dselect(&mut self, condition: Node, then: Lane, otherwise: Lane) -> Lane {
        let exponent = match (then.exponent, otherwise.exponent) {
            (None, None) => None,
            _ => {
                let (then, otherwise) = (self.exponent(then), self.exponent(otherwise));
                Some(self.builder.select(condition, then, otherwise))
            }
        };
        Lane {
            node: self.builder.select(condition, then.node, otherwise.node),
            exponent,
            zero: then.zero && otherwise.zero,
        }
    }

    /// A derivative rule over its operands in order, each a derivative or a
    /// value: checked in the ordinary range, and in the extended one by its
    /// parts, each derivative operand by its own.
    fn rule(&mut self, rule: SpiceRule, operands: &[RuleOperand]) -> Lane {
        let extended = self.layout.extended;
        let mut nodes = Vec::with_capacity(2 * operands.len());
        for operand in operands {
            match *operand {
                RuleOperand::Value(value) => nodes.push(value),
                RuleOperand::Derivative(lane) => {
                    nodes.push(lane.node);
                    if extended {
                        nodes.push(self.exponent(lane));
                    }
                }
            }
        }
        if extended {
            return self.extended(|part| ExtendedFunction::Rule(rule, part), &nodes);
        }
        let node = self.builder.call(SpiceCall::rule(rule), &nodes);
        self.dvalue(node)
    }

    /// `(d0·f0 + d1·f1) / (g0·h0 + g1·h1)`.
    #[allow(clippy::too_many_arguments)]
    fn product_ratio(
        &mut self,
        d0: Lane,
        f0: Node,
        d1: Lane,
        f1: Node,
        g0: Node,
        h0: Node,
        g1: Node,
        h1: Node,
    ) -> Lane {
        use RuleOperand::{Derivative, Value};
        self.rule(
            SpiceRule::ProductRatio,
            &[
                Derivative(d0),
                Value(f0),
                Derivative(d1),
                Value(f1),
                Value(g0),
                Value(h0),
                Value(g1),
                Value(h1),
            ],
        )
    }

    /// Either abandon flag: 1 where either is nonzero, else 0.
    fn or(&mut self, a: Option<Node>, b: Option<Node>) -> Option<Node> {
        match (a, b) {
            (None, flag) | (flag, None) => flag,
            (Some(a), Some(b)) => match (
                self.builder.constant_value(a),
                self.builder.constant_value(b),
            ) {
                (Some(0.0), _) => Some(b),
                (_, Some(0.0)) => Some(a),
                (Some(_), _) => Some(a),
                (_, Some(_)) => Some(b),
                (None, None) => {
                    let one = self.constant(1.0);
                    Some(self.builder.select(a, one, b))
                }
            },
        }
    }

    /// Per-lane `rule(lane)` over every lane of `lanes`.
    fn map_lanes(
        &mut self,
        lanes: &[Lane],
        mut rule: impl FnMut(&mut Self, Lane) -> Result<Lane, Unsupported>,
    ) -> Result<Vec<Lane>, Unsupported> {
        lanes.iter().map(|lane| rule(self, *lane)).collect()
    }

    /// `then` where `condition` holds, else `otherwise`, abandoned where
    /// either is.
    fn selected(&mut self, condition: Node, then: &Walked, otherwise: &Walked) -> Walked {
        let abandon = self.or(otherwise.abandon, then.abandon);
        let value = self.builder.select(condition, then.value, otherwise.value);
        let lanes = otherwise
            .lanes
            .iter()
            .zip(&then.lanes)
            .map(|(otherwise, then)| self.dselect(condition, *then, *otherwise))
            .collect();
        Walked {
            value,
            abandon,
            lanes,
        }
    }

    /// The lesser of `best` and `candidate`, or the greater one, as
    /// `comparison` says, with its slopes.
    fn extremum(&mut self, best: Walked, candidate: Walked, comparison: Comparison) -> Walked {
        let mut better = self.compare(comparison, candidate.value, best.value);
        if self.family == Family::Time {
            // Over time, a tie goes to the argument that leads.
            let tie = self.compare(Comparison::Equal, candidate.value, best.value);
            let leads = self.dcompare(comparison, candidate.lanes[0], best.lanes[0]);
            let zero = self.constant(0.0);
            let tied = self.builder.select(tie, leads, zero);
            let one = self.constant(1.0);
            better = self.builder.select(better, one, tied);
        }
        self.selected(better, &candidate, &best)
    }

    /// The derivative evaluator at `expr`, for every Newton input at once:
    /// what it computes, or that it abandons whatever the inputs.
    fn walk(&mut self, expr: &Expr) -> Result<Walk, Unsupported> {
        if self.family == Family::Time && !constant_over_time(expr) && !time_qualified(expr) {
            return Ok(Err(Abandoned));
        }
        Ok(match expr {
            Expr::Const(value) => {
                let value = self.literal(*value);
                self.leaf(value)
            }
            Expr::Time => {
                let value = self.variable(variable::TIME);
                if self.family == Family::Time {
                    let lanes = vec![self.dconst(1.0)];
                    Ok(Walked {
                        value,
                        abandon: None,
                        lanes,
                    })
                } else {
                    self.leaf(value)
                }
            }
            Expr::Frequency => {
                let value = self.variable(variable::FREQUENCY);
                self.leaf(value)
            }
            Expr::Temperature => {
                let value = self.variable(variable::TEMPERATURE);
                self.leaf(value)
            }
            Expr::ThermalVoltage => {
                let value = self.variable(variable::THERMAL_VOLTAGE);
                self.leaf(value)
            }
            Expr::Gmin => {
                let value = self.variable(variable::GMIN);
                self.leaf(value)
            }
            Expr::StringLiteral(_) => {
                let value = self.constant(0.0);
                self.leaf(value)
            }
            Expr::LookupTable { input, table } => {
                let Ok(input) = self.walk(input)? else {
                    return Ok(Err(Abandoned));
                };
                let index = self
                    .tables
                    .iter()
                    .position(|candidate| std::ptr::eq(*candidate, table))
                    .ok_or_else(|| Unsupported("a lookup table outside its program".into()))?;
                let value = self.lookup(LookupKind::Value, index, input.value)?;
                let slope = self.lookup(LookupKind::Slope, index, input.value)?;
                let lanes = self.map_lanes(&input.lanes, |this, lane| {
                    let still = this.compare_constant(Comparison::Equal, lane.node, 0.0);
                    let zero = this.dconst(0.0);
                    let carried = this.dmul(lane, slope);
                    Ok(this.dselect(still, zero, carried))
                })?;
                Ok(Walked {
                    value,
                    abandon: input.abandon,
                    lanes,
                })
            }
            Expr::NodeVoltage(name) => match self.program.node_map.get(name) {
                Some(&index) if index < self.layout.nodes => {
                    let value = self.builder.input(Input::Node(index));
                    Ok(self.input_leaf(value, index))
                }
                _ => Err(Abandoned),
            },
            Expr::BranchCurrent(name) => match self.program.branch_map.get(name) {
                Some(&index) if index < self.layout.branches => {
                    let value = self.builder.input(Input::Branch(index));
                    let lane = self.layout.nodes + index;
                    Ok(self.input_leaf(value, lane))
                }
                _ => Err(Abandoned),
            },
            Expr::Unary { op, operand } => {
                let Ok(operand) = self.walk(operand)? else {
                    return Ok(Err(Abandoned));
                };
                Ok(match op {
                    UnaryOp::Neg => {
                        let value = self.op_of(SpiceOp::Negate, &[operand.value]);
                        let lanes =
                            self.map_lanes(&operand.lanes, |this, lane| Ok(this.dneg(lane)))?;
                        Walked {
                            value,
                            abandon: operand.abandon,
                            lanes,
                        }
                    }
                    UnaryOp::Not => {
                        let value = self.op_of(SpiceOp::Not, &[operand.value]);
                        Walked {
                            value,
                            abandon: operand.abandon,
                            lanes: self.zero_lanes(),
                        }
                    }
                })
            }
            Expr::Binary {
                op,
                left: left_expr,
                right: right_expr,
            } => {
                let Ok(left) = self.walk(left_expr)? else {
                    return Ok(Err(Abandoned));
                };
                let Ok(right) = self.walk(right_expr)? else {
                    return Ok(Err(Abandoned));
                };
                if self.family == Family::Time
                    && matches!(
                        op,
                        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
                    )
                    && !(constant_over_time(left_expr) && constant_over_time(right_expr))
                {
                    return Ok(Ok(self.timed_comparison(*op, left, right)));
                }
                if matches!(self.family, Family::Physical(_) | Family::Time)
                    && *op == BinaryOp::Pow
                    && !constant_over_time(expr)
                {
                    return Ok(Ok(self.physical_power(left, right)));
                }
                Ok(self.binary(*op, left, right))
            }
            Expr::Function { func, args } => self.function(*func, args)?,
        })
    }

    fn leaf(&mut self, value: Node) -> Walk {
        Ok(Walked {
            value,
            abandon: None,
            lanes: self.zero_lanes(),
        })
    }

    /// Input `lane`'s value, whose derivative is 1 toward itself, or, along
    /// a direction, the rate the caller gives node input `lane`.
    fn input_leaf(&mut self, value: Node, lane: usize) -> Walked {
        let mut lanes = self.zero_lanes();
        match self.family {
            Family::Newton => lanes[lane] = self.dconst(1.0),
            Family::Direction => {
                let seed = self.layout.seed(lane);
                let exponent = self.layout.seed_exponent(lane);
                lanes[0] = Lane {
                    node: self.variable(seed),
                    exponent: self.layout.extended.then(|| self.variable(exponent)),
                    zero: false,
                };
            }
            Family::Physical(target) if target == lane => lanes[0] = self.dconst(1.0),
            Family::Physical(_) | Family::Time => {}
        }
        Walked {
            value,
            abandon: None,
            lanes,
        }
    }

    /// `left op right` once both operands are walked.
    fn binary(&mut self, op: BinaryOp, left: Walked, right: Walked) -> Walked {
        let abandon = self.or(left.abandon, right.abandon);
        let (l, r) = (left.value, right.value);
        let pairs: Vec<(Lane, Lane)> = left.lanes.into_iter().zip(right.lanes).collect();
        let (value, lanes) = match op {
            BinaryOp::Add => {
                let value = self.op_of(SpiceOp::Add, &[l, r]);
                let lanes = pairs.iter().map(|(a, b)| self.dadd(*a, *b)).collect();
                (value, lanes)
            }
            BinaryOp::Sub => {
                let value = self.op_of(SpiceOp::Subtract, &[l, r]);
                let lanes = pairs.iter().map(|(a, b)| self.dsub(*a, *b)).collect();
                (value, lanes)
            }
            BinaryOp::Mul => {
                let value = self.op_of(SpiceOp::Multiply, &[l, r]);
                let lanes = pairs
                    .iter()
                    .map(|(a, b)| {
                        let first = self.dmul(*a, r);
                        let second = self.dmul(*b, l);
                        self.dadd(first, second)
                    })
                    .collect();
                (value, lanes)
            }
            BinaryOp::Div => {
                let undefined = self.compare_constant(Comparison::Equal, r, 0.0);
                let abandon = self.or(abandon, Some(undefined));
                let value = self.op_of(SpiceOp::Divide, &[l, r]);
                let zero = self.constant(0.0);
                let lanes = pairs
                    .iter()
                    .map(|(a, b)| {
                        let negated = self.dneg(*b);
                        self.product_ratio(*a, r, negated, l, r, r, zero, zero)
                    })
                    .collect();
                return Walked {
                    value,
                    abandon,
                    lanes,
                };
            }
            BinaryOp::Mod => return self.modulo(abandon, l, r, &pairs),
            BinaryOp::Pow => return self.power(abandon, l, r, &pairs, PowerFunction::Pow),
            BinaryOp::Lt => (self.op_of(SpiceOp::Less, &[l, r]), self.zero_lanes()),
            BinaryOp::Le => (self.op_of(SpiceOp::LessEqual, &[l, r]), self.zero_lanes()),
            BinaryOp::Gt => (self.op_of(SpiceOp::Greater, &[l, r]), self.zero_lanes()),
            BinaryOp::Ge => (
                self.op_of(SpiceOp::GreaterEqual, &[l, r]),
                self.zero_lanes(),
            ),
            BinaryOp::Eq => (self.op_of(SpiceOp::Equal, &[l, r]), self.zero_lanes()),
            BinaryOp::Ne => (self.op_of(SpiceOp::NotEqual, &[l, r]), self.zero_lanes()),
            BinaryOp::And => (self.op_of(SpiceOp::And, &[l, r]), self.zero_lanes()),
            BinaryOp::Or => (self.op_of(SpiceOp::Or, &[l, r]), self.zero_lanes()),
        };
        Walked {
            value,
            abandon,
            lanes,
        }
    }

    /// `mod(l, r)`, abandoned where `r` is zero.
    fn modulo(
        &mut self,
        abandon: Option<Node>,
        l: Node,
        r: Node,
        pairs: &[(Lane, Lane)],
    ) -> Walked {
        let undefined = self.compare_constant(Comparison::Equal, r, 0.0);
        let abandon = self.or(abandon, Some(undefined));
        let value = self.op_of(SpiceOp::Modulo, &[l, r]);
        let ratio = self.builder.divide(l, r);
        let quotient = self.op_of(SpiceOp::Trunc, &[ratio]);
        let lanes = pairs
            .iter()
            .map(|(a, b)| {
                let scaled = self.dmul(*b, quotient);
                self.dsub(*a, scaled)
            })
            .collect();
        Walked {
            value,
            abandon,
            lanes,
        }
    }

    /// A power function: the value the evaluator carries and the rule its
    /// slope follows, by function and dialect.
    fn power(
        &mut self,
        abandon: Option<Node>,
        base: Node,
        exponent: Node,
        pairs: &[(Lane, Lane)],
        function: PowerFunction,
    ) -> Walked {
        let xyce = self.dialect == ExpressionDialect::Xyce;
        let (value, rule) = match (function, xyce) {
            (PowerFunction::Pow, false) => (
                self.op_of(SpiceOp::Pow, &[base, exponent]),
                SpiceRule::PowDerivative,
            ),
            (PowerFunction::Pow | PowerFunction::Pwr, true) => (
                self.op_of(SpiceOp::Pow, &[base, exponent]),
                SpiceRule::PowDerivativeXyce,
            ),
            (PowerFunction::Pwr | PowerFunction::Pwrs, false) => (
                self.signed_power(base, exponent),
                SpiceRule::SignedPowerDerivative,
            ),
            // Xyce's `pwrs` keeps the VM's value at a zero base.
            (PowerFunction::Pwrs, true) => {
                let at_zero = self.compare_constant(Comparison::Equal, base, 0.0);
                let operation = self.op_of(SpiceOp::Pwrs, &[base, exponent]);
                let signed = self.signed_power(base, exponent);
                (
                    self.builder.select(at_zero, operation, signed),
                    SpiceRule::SignedPowerDerivativeXyce,
                )
            }
        };
        let lanes = pairs
            .iter()
            .map(|&(a, b)| {
                use RuleOperand::{Derivative, Value};
                self.rule(
                    rule,
                    &[Value(base), Derivative(a), Value(exponent), Derivative(b)],
                )
            })
            .collect();
        Walked {
            value,
            abandon,
            lanes,
        }
    }

    /// The evaluator's sign-preserving magnitude power, `±(|x|^y)`. The
    /// power of a magnitude is the plain one, so the table's `pow` computes
    /// it.
    fn signed_power(&mut self, base: Node, exponent: Node) -> Node {
        let magnitude = self.builder.abs(base);
        let power = self.op_of(SpiceOp::Pow, &[magnitude, exponent]);
        let negative = self.compare_constant(Comparison::Less, base, 0.0);
        // A negative base flips the sign even for NaN, as pwrs does.
        let negated = self.builder.negate(power);
        self.builder.select(negative, negated, power)
    }

    /// Walk argument `index` of a function, as the evaluator's `eval_arg`
    /// does: a missing argument abandons.
    fn argument(&mut self, args: &[Expr], index: usize) -> Result<Walk, Unsupported> {
        match args.get(index) {
            Some(arg) => self.walk(arg),
            None => Ok(Err(Abandoned)),
        }
    }

    fn function(&mut self, func: Function, args: &[Expr]) -> Result<Walk, Unsupported> {
        macro_rules! arg {
            ($index:expr) => {
                match self.argument(args, $index)? {
                    Ok(walked) => walked,
                    Err(Abandoned) => return Ok(Err(Abandoned)),
                }
            };
        }
        let dialect = self.dialect;
        let xyce = dialect == ExpressionDialect::Xyce;
        Ok(Ok(match func {
            Function::Abs => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Abs, &[x.value]);
                let sign = self.call(SpiceFunction::Local(LocalFunction::Signum), &[x.value])?;
                let lanes = self.map_lanes(&x.lanes, |this, lane| Ok(this.dmul(lane, sign)))?;
                // Over time, |x| at zero leaves at the rate |x'|.
                let lanes = if self.family == Family::Time {
                    let at_zero = self.compare_constant(Comparison::Equal, x.value, 0.0);
                    let magnitude = Lane {
                        node: self.builder.abs(x.lanes[0].node),
                        ..x.lanes[0]
                    };
                    vec![self.dselect(at_zero, magnitude, lanes[0])]
                } else {
                    lanes
                };
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Sqrt => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Sqrt, &[x.value]);
                let at_zero = self.compare_constant(Comparison::Equal, value, 0.0);
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let half = this.dmul_constant(lane, 0.5);
                    let slope = this.ddiv(half, value);
                    let zero = this.dconst(0.0);
                    Ok(this.dselect(at_zero, zero, slope))
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Exp => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Exp, &[x.value]);
                self.slope_rule(x, value, value)
            }
            Function::Log | Function::Ln | Function::Log10 => {
                let x = arg!(0);
                let base10 = match func {
                    Function::Log => xyce,
                    Function::Log10 => true,
                    _ => false,
                };
                let op = if base10 {
                    self.log10_op()
                } else {
                    self.ln_op()
                };
                let value = self.op_of(op, &[x.value]);
                let clamped = self.logarithm_argument(x.value);
                let ln10 = self.constant(std::f64::consts::LN_10);
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let slope = this.ddiv(lane, clamped);
                    Ok(if base10 {
                        this.ddiv(slope, ln10)
                    } else {
                        slope
                    })
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Sin => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Sin, &[x.value]);
                let slope = self.op_of(SpiceOp::Cos, &[x.value]);
                self.slope_rule(x, value, slope)
            }
            Function::Cos => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Cos, &[x.value]);
                let sine = self.op_of(SpiceOp::Sin, &[x.value]);
                let slope = self.builder.negate(sine);
                self.slope_rule(x, value, slope)
            }
            Function::Tan => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Tan, &[x.value]);
                let cosine = self.op_of(SpiceOp::Cos, &[x.value]);
                let square = self.builder.multiply(cosine, cosine);
                let one = self.constant(1.0);
                let slope = self.builder.divide(one, square);
                self.slope_rule(x, value, slope)
            }
            Function::Asin | Function::Acos => {
                let x = arg!(0);
                let op = if func == Function::Asin {
                    SpiceOp::Asin
                } else {
                    SpiceOp::Acos
                };
                let value = self.op_of(op, &[x.value]);
                let square = self.builder.multiply(x.value, x.value);
                let one = self.constant(1.0);
                let complement = self.builder.subtract(one, square);
                let root = self.builder.sqrt(complement);
                let numerator = self.constant(if func == Function::Asin { 1.0 } else { -1.0 });
                let slope = self.builder.divide(numerator, root);
                self.slope_rule(x, value, slope)
            }
            Function::Atan => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Atan, &[x.value]);
                let one = self.constant(1.0);
                let zero = self.dconst(0.0);
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    Ok(this.product_ratio(lane, one, zero, zero.node, one, one, x.value, x.value))
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Atan2 => {
                let y = arg!(0);
                let x = arg!(1);
                let x_zero = self.compare_constant(Comparison::Equal, x.value, 0.0);
                let y_zero = self.compare_constant(Comparison::Equal, y.value, 0.0);
                let zero = self.constant(0.0);
                let undefined = self.builder.select(x_zero, y_zero, zero);
                let abandon = self.or(y.abandon, x.abandon);
                let abandon = self.or(abandon, Some(undefined));
                let value = self.op_of(SpiceOp::Atan2, &[y.value, x.value]);
                let mut lanes = Vec::with_capacity(y.lanes.len());
                for (dy, dx) in y.lanes.iter().zip(&x.lanes) {
                    let negated = self.dneg(*dx);
                    lanes.push(self.product_ratio(
                        *dy, x.value, negated, y.value, x.value, x.value, y.value, y.value,
                    ));
                }
                Walked {
                    value,
                    abandon,
                    lanes,
                }
            }
            Function::Sinh => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Sinh, &[x.value]);
                let slope = self.op_of(SpiceOp::Cosh, &[x.value]);
                self.slope_rule(x, value, slope)
            }
            Function::Cosh => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Cosh, &[x.value]);
                let slope = self.op_of(SpiceOp::Sinh, &[x.value]);
                self.slope_rule(x, value, slope)
            }
            Function::Tanh if xyce => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::XyceTanh, &[x.value]);
                let above = self.compare_constant(
                    Comparison::GreaterEqual,
                    x.value,
                    -XYCE_TANH_SATURATION_THRESHOLD,
                );
                let below = self.compare_constant(
                    Comparison::LessEqual,
                    x.value,
                    XYCE_TANH_SATURATION_THRESHOLD,
                );
                let zero = self.constant(0.0);
                let inside = self.builder.select(above, below, zero);
                let cosh = self.op_of(SpiceOp::Cosh, &[x.value]);
                let square = self.builder.multiply(cosh, cosh);
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let slope = this.ddiv(lane, square);
                    let zero = this.dconst(0.0);
                    Ok(this.dselect(inside, slope, zero))
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Tanh => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Tanh, &[x.value]);
                let magnitude = self.builder.abs(x.value);
                let minus_two = self.constant(-2.0);
                let argument = self.builder.multiply(minus_two, magnitude);
                let decay = self.op_of(SpiceOp::Exp, &[argument]);
                let one = self.constant(1.0);
                let denominator = self.builder.add(one, decay);
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let scaled = this.dmul_constant(lane, 4.0);
                    let once = this.ddiv(scaled, denominator);
                    let twice = this.ddiv(once, denominator);
                    Ok(this.rule(
                        SpiceRule::MultiplyExp,
                        &[RuleOperand::Derivative(twice), RuleOperand::Value(argument)],
                    ))
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Asinh => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Asinh, &[x.value]);
                let hypot = self.call(SpiceFunction::Local(LocalFunction::Hypot1), &[x.value])?;
                let lanes = self.map_lanes(&x.lanes, |this, lane| Ok(this.ddiv(lane, hypot)))?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Acosh => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Acosh, &[x.value]);
                let one = self.constant(1.0);
                let below = self.builder.subtract(x.value, one);
                let below = self.builder.sqrt(below);
                let above = self.builder.add(x.value, one);
                let above = self.builder.sqrt(above);
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let once = this.ddiv(lane, below);
                    Ok(this.ddiv(once, above))
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Atanh => {
                let x = arg!(0);
                let op = SpiceOp::atanh(dialect);
                let value = self.op_of(op, &[x.value]);
                let one = self.constant(1.0);
                let square = self.builder.multiply(x.value, x.value);
                let complement = self.builder.subtract(one, square);
                let inside = if xyce {
                    let lower = self.compare_constant(
                        Comparison::GreaterEqual,
                        x.value,
                        XYCE_ATANH_EPSILON - 1.0,
                    );
                    let upper = self.compare_constant(
                        Comparison::LessEqual,
                        x.value,
                        1.0 - XYCE_ATANH_EPSILON,
                    );
                    let zero = self.constant(0.0);
                    Some(self.builder.select(lower, upper, zero))
                } else {
                    None
                };
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let slope = this.ddiv(lane, complement);
                    Ok(match inside {
                        Some(inside) => {
                            let zero = this.dconst(0.0);
                            this.dselect(inside, slope, zero)
                        }
                        None => slope,
                    })
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Trunc
            | Function::Floor
            | Function::Ceil
            | Function::Round
            | Function::Sign
            | Function::Stp
            | Function::Ustep
            | Function::Eq0
            | Function::Ne0
            | Function::Gt0
            | Function::Lt0
            | Function::Ge0
            | Function::Le0 => {
                let x = arg!(0);
                let op = match func {
                    Function::Trunc => SpiceOp::Trunc,
                    Function::Floor => SpiceOp::Floor,
                    Function::Ceil => SpiceOp::Ceil,
                    Function::Round => SpiceOp::Round,
                    Function::Sign => SpiceOp::Sign,
                    Function::Stp => SpiceOp::Stp,
                    Function::Ustep => SpiceOp::Ustep,
                    Function::Eq0 => SpiceOp::Eq0,
                    Function::Ne0 => SpiceOp::Ne0,
                    Function::Gt0 => SpiceOp::Gt0,
                    Function::Lt0 => SpiceOp::Lt0,
                    Function::Ge0 => SpiceOp::Ge0,
                    _ => SpiceOp::Le0,
                };
                let value = self.op_of(op, &[x.value]);
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes: self.zero_lanes(),
                }
            }
            Function::Sqr => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::Sqr, &[x.value]);
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let doubled = this.dmul_constant(lane, 2.0);
                    Ok(this.dmul(doubled, x.value))
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Pwr | Function::Pwrs | Function::Pow => {
                let base = arg!(0);
                let exponent = arg!(1);
                let abandon = self.or(base.abandon, exponent.abandon);
                let pairs: Vec<(Lane, Lane)> = base
                    .lanes
                    .iter()
                    .copied()
                    .zip(exponent.lanes.iter().copied())
                    .collect();
                let function = match func {
                    Function::Pwr => PowerFunction::Pwr,
                    Function::Pwrs => PowerFunction::Pwrs,
                    _ => PowerFunction::Pow,
                };
                self.power(abandon, base.value, exponent.value, &pairs, function)
            }
            Function::Limit => match args.len() {
                2 => arg!(0),
                3 => {
                    let x = arg!(0);
                    let lower = arg!(1);
                    let upper = arg!(2);
                    if xyce {
                        // Xyce drops the slope of a bound.
                        let abandon = self.or(x.abandon, lower.abandon);
                        let abandon = self.or(abandon, upper.abandon);
                        let operands = [x.value, lower.value, upper.value];
                        let value = self.op_of(SpiceOp::limit(dialect), &operands);
                        let retains = SpiceFunction::Local(LocalFunction::XyceLimitRetains);
                        let retains = self.call(retains, &operands)?;
                        let lanes = self.map_lanes(&x.lanes, |this, lane| {
                            let zero = this.dconst(0.0);
                            Ok(this.dselect(retains, lane, zero))
                        })?;
                        Walked {
                            value,
                            abandon,
                            lanes,
                        }
                    } else {
                        // The middle one of the three, with its own slope.
                        let swapped = self.compare(Comparison::Greater, lower.value, upper.value);
                        let least = self.selected(swapped, &upper, &lower);
                        let most = self.selected(swapped, &lower, &upper);
                        let below = self.extremum(x, most, Comparison::Less);
                        self.extremum(below, least, Comparison::Greater)
                    }
                }
                _ => return Ok(Err(Abandoned)),
            },
            Function::Min | Function::Max => {
                let mut best = arg!(0);
                let comparison = if func == Function::Min {
                    Comparison::Less
                } else {
                    Comparison::Greater
                };
                for index in 1..args.len() {
                    let candidate = arg!(index);
                    best = self.extremum(best, candidate, comparison);
                }
                best
            }
            Function::HspiceSign => {
                let magnitude = arg!(0);
                let polarity = arg!(1);
                let abandon = self.or(magnitude.abandon, polarity.abandon);
                let value = self.op_of(SpiceOp::HspiceSign, &[magnitude.value, polarity.value]);
                let sign = self.ordered_sign(polarity.value);
                let nonnegative =
                    self.compare_constant(Comparison::GreaterEqual, magnitude.value, 0.0);
                let lanes = self.map_lanes(&magnitude.lanes, |this, lane| {
                    let negated = this.dneg(lane);
                    let oriented = this.dselect(nonnegative, lane, negated);
                    Ok(this.dmul(oriented, sign))
                })?;
                Walked {
                    value,
                    abandon,
                    lanes,
                }
            }
            Function::Uramp => {
                let x = arg!(0);
                let mut value = self.op_of(SpiceOp::Uramp, &[x.value]);
                let rising = self.compare_constant(Comparison::Greater, x.value, 0.0);
                let mut lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let zero = this.dconst(0.0);
                    Ok(this.dselect(rising, lane, zero))
                })?;
                if self.family == Family::Time {
                    // Over time, uramp at zero is +0 leaving at max(x', 0).
                    let at_zero = self.compare_constant(Comparison::Equal, x.value, 0.0);
                    let positive_zero = self.constant(0.0);
                    value = self.builder.select(at_zero, positive_zero, value);
                    let lane = x.lanes[0];
                    let onward = self.compare_constant(Comparison::GreaterEqual, lane.node, 0.0);
                    let zero = self.dconst(0.0);
                    let leaving = self.dselect(onward, lane, zero);
                    lanes = vec![self.dselect(at_zero, leaving, lanes[0])];
                }
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::U2 => {
                let x = arg!(0);
                let value = self.op_of(SpiceOp::U2, &[x.value]);
                let above = self.compare_constant(Comparison::Greater, x.value, 0.0);
                let below = self.compare_constant(Comparison::Less, x.value, 1.0);
                let zero = self.constant(0.0);
                let inside = self.builder.select(above, below, zero);
                let lanes = self.map_lanes(&x.lanes, |this, lane| {
                    let zero = this.dconst(0.0);
                    Ok(this.dselect(inside, lane, zero))
                })?;
                Walked {
                    value,
                    abandon: x.abandon,
                    lanes,
                }
            }
            Function::Mod => {
                let left = arg!(0);
                let right = arg!(1);
                let abandon = self.or(left.abandon, right.abandon);
                let pairs: Vec<(Lane, Lane)> = left
                    .lanes
                    .iter()
                    .copied()
                    .zip(right.lanes.iter().copied())
                    .collect();
                self.modulo(abandon, left.value, right.value, &pairs)
            }
            Function::Table | Function::Pwl => {
                if args.len() < 3 {
                    return Ok(Err(Abandoned));
                }
                let x = arg!(0);
                let mut abandon = x.abandon;
                let mut knots = Vec::with_capacity(args.len() - 1);
                for pair in args[1..].chunks(2) {
                    if pair.len() < 2 {
                        return Ok(Err(Abandoned));
                    }
                    let Ok(px) = self.walk(&pair[0])? else {
                        return Ok(Err(Abandoned));
                    };
                    let Ok(py) = self.walk(&pair[1])? else {
                        return Ok(Err(Abandoned));
                    };
                    abandon = self.or(abandon, px.abandon);
                    abandon = self.or(abandon, py.abandon);
                    knots.push(px.value);
                    knots.push(py.value);
                }
                let (walked, derivative, extended) = if func == Function::Table {
                    (
                        TableFunction::TableWalk,
                        TableFunction::TableDerivative,
                        [
                            TableFunction::TableExtended,
                            TableFunction::TableExtendedExponent,
                        ],
                    )
                } else {
                    (
                        TableFunction::PwlWalk,
                        TableFunction::PwlDerivative,
                        [
                            TableFunction::PwlExtended,
                            TableFunction::PwlExtendedExponent,
                        ],
                    )
                };
                let value = self.table_call(walked, &[x.value], &knots)?;
                let mut lanes = Vec::with_capacity(x.lanes.len());
                for &lane in &x.lanes {
                    lanes.push(if self.layout.extended {
                        let leading = [x.value, lane.node, self.exponent(lane)];
                        let [node, exponent] =
                            extended.map(|function| self.table_call(function, &leading, &knots));
                        Lane {
                            node: node?,
                            exponent: Some(exponent?),
                            zero: false,
                        }
                    } else {
                        let node = self.table_call(derivative, &[x.value, lane.node], &knots)?;
                        self.dvalue(node)
                    });
                }
                Walked {
                    value,
                    abandon,
                    lanes,
                }
            }
            Function::TableFile
            | Function::FastTable
            | Function::FastTableFile
            | Function::Cubic
            | Function::CubicFile
            | Function::Akima
            | Function::AkimaFile
            | Function::Wodicka
            | Function::WodickaFile
            | Function::Barycentric
            | Function::BarycentricFile => {
                let value = self.constant(0.0);
                return Ok(self.leaf(value));
            }
            Function::SpicePulse
            | Function::SpiceSin
            | Function::SpiceExp
            | Function::SpiceSffm
                if self.family == Family::Time =>
            {
                return Err(Unsupported(
                    "a source waveform's derivative over time".into(),
                ));
            }
            Function::Sdt
            | Function::IdtMod
            | Function::SpicePulse
            | Function::SpiceSin
            | Function::SpiceExp
            | Function::SpiceSffm => return Ok(Err(Abandoned)),
            Function::Wrap => {
                // The turns taken out are a constant between two wraps, and
                // the modulus is one for the whole run.
                let x = arg!(0);
                let modulus = arg!(1);
                Walked {
                    value: self.wrap(x.value, modulus.value),
                    abandon: self.or(x.abandon, modulus.abandon),
                    lanes: x.lanes,
                }
            }
            Function::SmallSig => {
                let value = self.variable(variable::SMALL_SIGNAL);
                return Ok(self.leaf(value));
            }
            Function::Rand | Function::Random | Function::White => {
                let x = arg!(0);
                let (seed, abandon) = if args.len() == 2 {
                    let seed = arg!(1);
                    (seed.value, self.or(x.abandon, seed.abandon))
                } else {
                    (self.constant(DEFAULT_RANDOM_SEED), x.abandon)
                };
                let value = self.op_of(random_op(func), &[x.value, seed]);
                let slope = match func {
                    Function::Rand => LocalFunction::RandSlope,
                    Function::Random => LocalFunction::RandomSlope,
                    _ => LocalFunction::WhiteSlope,
                };
                let slope = self.call(SpiceFunction::Local(slope), &[x.value, seed])?;
                let lanes = self.map_lanes(&x.lanes, |this, lane| Ok(this.dmul(lane, slope)))?;
                Walked {
                    value,
                    abandon,
                    lanes,
                }
            }
            Function::If => {
                let condition = arg!(0);
                if self.family == Family::Time
                    && !constant_over_time(&args[0])
                    && !matches!(
                        &args[0],
                        Expr::Binary {
                            op: BinaryOp::Lt
                                | BinaryOp::Le
                                | BinaryOp::Gt
                                | BinaryOp::Ge
                                | BinaryOp::Eq
                                | BinaryOp::Ne
                                | BinaryOp::And
                                | BinaryOp::Or,
                            ..
                        }
                    )
                {
                    // Over time, a condition passing through zero takes the
                    // first arm while it moves, and abandons where it is
                    // still; the second arm is never walked.
                    let then = self.argument(args, 1)?;
                    let then = self.arm(then);
                    let at_zero = self.compare_constant(Comparison::Equal, condition.value, 0.0);
                    let still =
                        self.compare_constant(Comparison::Equal, condition.lanes[0].node, 0.0);
                    let zero = self.constant(0.0);
                    let stalled = self.builder.select(at_zero, still, zero);
                    let abandon = self.or(condition.abandon, then.abandon);
                    let abandon = self.or(abandon, Some(stalled));
                    return Ok(Ok(Walked { abandon, ..then }));
                }
                let then = self.argument(args, 1)?;
                let otherwise = self.argument(args, 2)?;
                let (then, otherwise) = (self.arm(then), self.arm(otherwise));
                let value = self
                    .builder
                    .select(condition.value, then.value, otherwise.value);
                let arm_abandon = match (then.abandon, otherwise.abandon) {
                    (None, None) => None,
                    (then_flag, otherwise_flag) => {
                        let zero = self.constant(0.0);
                        Some(self.builder.select(
                            condition.value,
                            then_flag.unwrap_or(zero),
                            otherwise_flag.unwrap_or(zero),
                        ))
                    }
                };
                let abandon = self.or(condition.abandon, arm_abandon);
                let lanes = then
                    .lanes
                    .iter()
                    .zip(&otherwise.lanes)
                    .map(|(a, b)| self.dselect(condition.value, *a, *b))
                    .collect();
                Walked {
                    value,
                    abandon,
                    lanes,
                }
            }
        }))
    }

    /// An `if` arm as its select reads it: an arm the evaluator abandons
    /// abandons where it is taken.
    fn arm(&mut self, walk: Walk) -> Walked {
        match walk {
            Ok(walked) => walked,
            Err(Abandoned) => {
                let one = self.constant(1.0);
                Walked {
                    value: self.constant(0.0),
                    abandon: Some(one),
                    lanes: self.zero_lanes(),
                }
            }
        }
    }

    /// The physical kernel: toward each input as a physical event coordinate,
    /// then toward time, the abandon flag and the derivative of each, one
    /// walk apiece.
    fn physical(&mut self, source: &Expr) -> Result<(), Unsupported> {
        let inputs = self.layout.nodes + self.layout.branches;
        for index in 0..=inputs {
            self.family = if index < inputs {
                Family::Physical(index)
            } else {
                Family::Time
            };
            let (flag, derivative) = match self.walk(source)? {
                Ok(walked) => {
                    let flag = walked.abandon.unwrap_or_else(|| self.constant(0.0));
                    (flag, walked.lanes[0])
                }
                Err(Abandoned) => (self.constant(1.0), self.dconst(f64::NAN)),
            };
            let slot = self.layout.physical(index);
            self.builder.output(slot, flag);
            self.builder.output(slot + 1, derivative.node);
            if self.layout.extended {
                let exponent = self.exponent(derivative);
                self.builder.output(slot + 2, exponent);
            }
        }
        Ok(())
    }

    /// An order comparison over time: where its operands tie, the one that
    /// moves up wins and the derivative is abandoned if neither does.
    fn timed_comparison(&mut self, op: BinaryOp, left: Walked, right: Walked) -> Walked {
        let (l, r) = (left.value, right.value);
        let (dl, dr) = (left.lanes[0], right.lanes[0]);
        let plain = self.binary(op, left, right);
        let tie = self.compare(Comparison::Equal, l, r);
        let level = self.dcompare(Comparison::Equal, dl, dr);
        let zero = self.constant(0.0);
        let stalled = self.builder.select(tie, level, zero);
        let rising = self.dcompare(Comparison::Greater, dl, dr);
        let truth = match op {
            BinaryOp::Gt | BinaryOp::Ge => self.select_constants(rising, 1.0, 0.0),
            _ => self.select_constants(rising, 0.0, 1.0),
        };
        let value = self.builder.select(tie, truth, plain.value);
        let abandon = self.or(plain.abandon, Some(stalled));
        Walked {
            value,
            abandon,
            lanes: plain.lanes,
        }
    }

    /// `left ** right` with a base that varies: the polynomial rule, which
    /// abandons unless the exponent is a fixed whole number of at least
    /// zero, and has slope 0 at the exponent 0.
    fn physical_power(&mut self, left: Walked, right: Walked) -> Walked {
        let abandon = self.or(left.abandon, right.abandon);
        let (base, exponent) = (left.value, right.value);
        let (d_base, d_exponent) = (left.lanes[0], right.lanes[0]);
        let magnitude = self.builder.abs(exponent);
        let finite = self.compare_constant(Comparison::Less, magnitude, f64::INFINITY);
        let negative = self.compare_constant(Comparison::Less, exponent, 0.0);
        let whole = self.op_of(SpiceOp::Trunc, &[exponent]);
        let fraction = self.op_of(SpiceOp::Subtract, &[exponent, whole]);
        let fractional = self.compare_constant(Comparison::NotEqual, fraction, 0.0);
        let moving = self.compare_constant(Comparison::NotEqual, d_exponent.node, 0.0);
        let one = self.constant(1.0);
        let unfit = self.builder.select(fractional, one, moving);
        let unfit = self.builder.select(negative, one, unfit);
        let unfit = self.builder.select(finite, unfit, one);
        let abandon = self.or(abandon, Some(unfit));
        // A whole exponent of at least zero, where the plain power is the
        // table's.
        let value = self.op_of(SpiceOp::Pow, &[base, exponent]);
        let lowered = self.op_of(SpiceOp::Subtract, &[exponent, one]);
        let power = self.op_of(SpiceOp::Pow, &[base, lowered]);
        let scaled = self.dmul(d_base, exponent);
        let slope = self.dmul(scaled, power);
        let at_zero = self.compare_constant(Comparison::Equal, exponent, 0.0);
        let zero = self.dconst(0.0);
        Walked {
            value,
            abandon,
            lanes: vec![self.dselect(at_zero, zero, slope)],
        }
    }

    /// The argument a logarithm takes of `x` in the lowering's domain: `x`
    /// raised to the smallest argument (NaN included), and NaN below zero in
    /// the IEEE domain.
    fn logarithm_argument(&mut self, x: Node) -> Node {
        let inside = self.compare_constant(Comparison::GreaterEqual, x, LOGARITHM_MIN_ARGUMENT);
        let floor = self.constant(LOGARITHM_MIN_ARGUMENT);
        let guarded = self.builder.select(inside, x, floor);
        match self.domain {
            LogarithmDomain::Guarded => guarded,
            LogarithmDomain::Ieee => {
                let negative = self.compare_constant(Comparison::Less, x, 0.0);
                let nan = self.constant(f64::NAN);
                self.builder.select(negative, nan, guarded)
            }
        }
    }

    /// `value` and its slope `slope`, carried as `slope · d` on every lane.
    fn slope_rule(&mut self, x: Walked, value: Node, slope: Node) -> Walked {
        let lanes = x.lanes.iter().map(|lane| self.dmul(*lane, slope)).collect();
        Walked {
            value,
            abandon: x.abandon,
            lanes,
        }
    }
}

/// Whether the derivative evaluator differentiates `expr` over time, one of
/// its operands at least varying in time.
fn time_qualified(expr: &Expr) -> bool {
    match expr {
        Expr::Time
        | Expr::NodeVoltage(_)
        | Expr::BranchCurrent(_)
        | Expr::Unary {
            op: UnaryOp::Neg, ..
        } => true,
        Expr::Binary {
            op:
                BinaryOp::Add
                | BinaryOp::Sub
                | BinaryOp::Mul
                | BinaryOp::Div
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge,
            ..
        } => true,
        Expr::Binary {
            op: BinaryOp::Pow,
            right,
            ..
        } => constant_over_time(right),
        Expr::Function {
            func:
                Function::Abs
                | Function::Exp
                | Function::Sin
                | Function::Cos
                | Function::Tan
                | Function::Atan
                | Function::Sinh
                | Function::Cosh
                | Function::Tanh
                | Function::Asinh
                | Function::Sqr
                | Function::Min
                | Function::Max
                | Function::Uramp
                | Function::If,
            ..
        } => true,
        Expr::Function {
            func:
                Function::SpicePulse | Function::SpiceSin | Function::SpiceExp | Function::SpiceSffm,
            args,
        } => args.iter().all(constant_over_time),
        _ => false,
    }
}

/// One operand of a derivative rule.
#[derive(Clone, Copy)]
enum RuleOperand {
    Derivative(Lane),
    Value(Node),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerFunction {
    Pow,
    Pwr,
    Pwrs,
}

#[derive(Clone, Copy)]
enum LookupKind {
    Value,
    Slope,
}

fn random_op(function: Function) -> SpiceOp {
    match function {
        Function::Rand => SpiceOp::Rand,
        Function::Random => SpiceOp::Random,
        _ => SpiceOp::White,
    }
}
