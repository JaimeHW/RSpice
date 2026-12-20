//! The kernel installed on one behavioural expression's program.

use super::Kernels;
use super::install::{
    compile_entries, compile_jets, compile_physical, compile_rounding, compile_taylor,
};
use super::lower::{Abandon, Entries, Entry, Layout, variable};
use crate::Value;
use crate::config::ExpressionDialect;
use crate::expr::behavioral_derivative::{BehavioralDerivativeContext, DerivativeTarget};
use crate::expr::{
    CompiledExpr, Context, Derivative, ExpressionKernel, KernelDecline, Linearized,
    LogarithmDomain, LookupTable, Partials, SdtState, record_kernel_decline,
};
use rspice_veriloga::spice_kernel::{Arrays, KnotTable, RunError, Tables};
use rspice_veriloga_runtime::spice_expr::{JetTape, with_jet_tape};
use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock};

/// One shape's compiled entries, shared by every expression of that shape.
#[derive(Debug)]
pub(super) struct CompiledShape {
    pub(super) kernels: Arc<Kernels>,
    /// Each entry's index in `kernels`, by [`Entry`]; `None` for one the
    /// shape's owners do not call.
    pub(super) entries: [Option<usize>; Entry::ALL.len()],
    pub(super) layout: Layout,
    /// The `sdt` occurrences whose trial state the entries write.
    pub(super) sdt: Box<[usize]>,
}

/// A compiled shape bound to one expression's literals.
pub(super) struct InstalledKernel {
    pub(super) shape: Arc<CompiledShape>,
    pub(super) pool: Box<[f64]>,
    pub(super) knots: Box<[KnotTable]>,
    pub(super) dialect: ExpressionDialect,
    pub(super) domain: LogarithmDomain,
    /// The kernel of the physical event derivatives, compiled when an event
    /// solve first asks for them: few circuits take one. `None` where the
    /// expression has none.
    pub(super) physical: OnceLock<Option<Box<InstalledKernel>>>,
    /// The kernel of the value's rounding bound, compiled when the owner's
    /// residual check first asks for it, which it rarely does. `None` where
    /// the owner reads no bound.
    pub(super) rounding: Option<OnceLock<Option<Box<InstalledKernel>>>>,
    /// The kernels of the time-derivative steps, by the logarithm domain of
    /// the context they run in, each compiled when a solve first asks in
    /// that domain: a periodic or event solve of a time expression, which
    /// may differ from the expression's own domain. `None` where the
    /// expression has none.
    pub(super) jets: [OnceLock<Option<Box<InstalledKernel>>>; 2],
    /// The kernels of the time derivatives with their arithmetic inline,
    /// each compiled when a solve first asks for its order in a logarithm
    /// domain.
    pub(super) taylor: TaylorKernels,
    /// This expression's kernel in each other dialect and logarithm domain,
    /// by [`sibling_place`], each compiled when a call first asks in them:
    /// a periodic solve's context may differ from the circuit's own.
    pub(super) siblings: [OnceLock<Option<Box<InstalledKernel>>>; 4],
    /// The shared cache budget those kernels compile within.
    pub(super) cache_bytes: usize,
}

impl std::fmt::Debug for InstalledKernel {
    /// Without the kernels compiled on first use: caches, which leave an
    /// expression reading as it did before a solve asked for one.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstalledKernel")
            .field("shape", &self.shape)
            .field("pool", &self.pool)
            .field("knots", &self.knots)
            .field("dialect", &self.dialect)
            .field("domain", &self.domain)
            .field("cache_bytes", &self.cache_bytes)
            .finish_non_exhaustive()
    }
}

/// A kernel compiled on first use, or `None` where it does not compile.
type Compiled = Option<Arc<InstalledKernel>>;

/// The Taylor kernels of one expression, by logarithm domain and order.
#[derive(Default)]
pub(super) struct TaylorKernels {
    /// The first order a solve asks for in each domain, and its kernel: the
    /// one a solve asks for every time after.
    first: [OnceLock<(usize, Compiled)>; 2],
    /// Every other order asked for, by domain and order.
    others: Mutex<Vec<(usize, usize, Compiled)>>,
}

impl TaylorKernels {
    /// `run` on the kernel of `order` in `domain`, compiled by `compile`
    /// where none was asked for before; `None` where it does not compile.
    fn with<R>(
        &self,
        domain: LogarithmDomain,
        order: usize,
        compile: impl FnOnce() -> Option<InstalledKernel>,
        run: impl FnOnce(&InstalledKernel) -> Option<R>,
    ) -> Option<R> {
        let place = match domain {
            LogarithmDomain::Guarded => 0,
            LogarithmDomain::Ieee => 1,
        };
        let mut compile = Some(compile);
        let (first, kernel) = self.first[place].get_or_init(|| {
            (
                order,
                compile.take().and_then(|compile| compile()).map(Arc::new),
            )
        });
        if *first == order {
            return run(kernel.as_deref()?);
        }
        let kernel = {
            let mut others = self
                .others
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            match others.iter().find(|(other_place, other_order, _)| {
                *other_place == place && *other_order == order
            }) {
                Some((_, _, kernel)) => kernel.clone(),
                None => {
                    let kernel = compile.take().and_then(|compile| compile()).map(Arc::new);
                    others.push((place, order, kernel.clone()));
                    kernel
                }
            }
        };
        run(&*kernel?)
    }
}

/// The most variables a call keeps on its own stack: a value call with no
/// `sdt` needs seven, and a linearization with up to seven inputs sixteen.
const STACK_VARIABLES: usize = 16;

/// The most variables a short call keeps on its stack: a linearization of up
/// to seven inputs.
const SHORT_VARIABLES: usize = 16;

thread_local! {
    /// The variables of a call too large for the stack: the context, then the
    /// outputs. No kernel calls another, so a call never finds it borrowed.
    static VARIABLES: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
}

/// `f` over `count` variables, all zero.
#[inline(always)]
fn with_variables<R>(count: usize, f: impl FnOnce(&mut [f64]) -> R) -> R {
    if count <= STACK_VARIABLES {
        let mut stack = [0.0; STACK_VARIABLES];
        f(&mut stack[..count])
    } else {
        VARIABLES.with(|cell| {
            let mut buffer = cell.borrow_mut();
            buffer.clear();
            buffer.resize(count, 0.0);
            f(&mut buffer)
        })
    }
}

/// Write the context variables `environment` names into `variables`, as
/// both the short and the general call do.
#[inline(always)]
fn write_environment(
    environment: u8,
    variables: &mut [f64],
    time: Value,
    frequency: Value,
    temperature: Value,
    gmin: Value,
    program: &CompiledExpr,
) {
    if environment == 0 {
        return;
    }
    variables[variable::TIME] = time;
    variables[variable::FREQUENCY] = frequency;
    variables[variable::TEMPERATURE] = temperature;
    variables[variable::GMIN] = gmin;
    if environment & (1 << variable::THERMAL_VOLTAGE) != 0 {
        variables[variable::THERMAL_VOLTAGE] =
            crate::constants::thermal_voltage(crate::constants::celsius_to_kelvin(temperature));
    }
    if environment & (1 << variable::SMALL_SIGNAL) != 0 {
        variables[variable::SMALL_SIGNAL] = program.small_signal_value();
    }
}

/// The `sdt` history a call reads, and whether the call leaves its trial
/// state there.
enum History<'a> {
    /// Read the accepted state, and leave the trial state.
    Trial(&'a mut [SdtState]),
    /// Read the accepted state alone.
    Accepted(&'a [SdtState]),
}

impl History<'_> {
    fn accepted(&self, index: usize) -> SdtState {
        let states: &[SdtState] = match self {
            Self::Trial(states) => states,
            Self::Accepted(states) => states,
        };
        states.get(index).copied().unwrap_or_default()
    }
}

/// What one call reads besides its literals.
struct Point<'a> {
    nodes: &'a [Value],
    branches: &'a [Value],
    time: Value,
    frequency: Value,
    temperature: Value,
    gmin: Value,
    /// The program, whose `smallsig()` constant the kernel reads.
    program: &'a CompiledExpr,
    tables: &'a [LookupTable],
}

impl InstalledKernel {
    fn layout(&self) -> &Layout {
        &self.shape.layout
    }

    /// `entry`'s index among the shape's kernels, counting the decline when
    /// the owner was given none: it calls no evaluator that would use it.
    #[inline(always)]
    fn entry(&self, entry: Entry) -> Option<usize> {
        let index = self.shape.entries[entry as usize];
        if index.is_none() {
            record_kernel_decline(KernelDecline::Family);
        }
        index
    }

    /// Whether this kernel computes for `dialect` and `domain`, counting the
    /// decline where it does not.
    fn accepts(&self, dialect: ExpressionDialect, domain: LogarithmDomain) -> bool {
        dialect == self.dialect && domain == self.domain
    }

    /// This expression's kernel in `dialect` and `domain`, which differ
    /// from its own, with the entries this one has, compiled from `program`
    /// when a call first asks; `None`, the decline counted, where it does
    /// not compile.
    #[cold]
    fn sibling(
        &self,
        program: &CompiledExpr,
        dialect: ExpressionDialect,
        domain: LogarithmDomain,
    ) -> Option<&InstalledKernel> {
        let kernel = self.siblings[sibling_place(dialect, domain)].get_or_init(|| {
            let entries = Entry::ALL
                .into_iter()
                .filter(|&entry| {
                    self.shape.entries[entry as usize].is_some()
                        && !matches!(
                            entry,
                            Entry::Physical | Entry::Rounding | Entry::Jets | Entry::Taylor
                        )
                })
                .fold(None, |entries: Option<Entries>, entry| {
                    Some(entries.map_or(Entries::only(entry), |entries| {
                        entries.with(Entries::only(entry))
                    }))
                })?;
            let mut kernel = compile_entries(
                program,
                dialect,
                domain,
                self.cache_bytes,
                entries,
                "Behavioural source",
                0,
            )?;
            kernel.rounding = self.rounding.as_ref().map(|_| OnceLock::new());
            Some(Box::new(kernel))
        });
        match kernel {
            Some(kernel) => Some(kernel),
            None => {
                record_kernel_decline(KernelDecline::Context);
                None
            }
        }
    }

    /// Run entry `entry` at `point` with `sdt`'s accepted history and the
    /// direction `seeds`, all regular, leave its trial state in `sdt` where
    /// that takes one, then hand the variables, outputs included, and
    /// whether a derivative went wide, to `read`. `None`, the decline counted and nothing changed,
    /// when the point holds fewer node or branch values than the kernel
    /// reads.
    #[allow(clippy::too_many_arguments)]
    fn run<R>(
        &self,
        entry: usize,
        variables: usize,
        point: &Point<'_>,
        mut sdt: History<'_>,
        seeds: &[Derivative],
        read: impl FnOnce(&[f64], bool) -> R,
    ) -> Option<R> {
        let layout = self.layout();
        with_variables(variables, |buffer| {
            // Only the context variables the kernels read.
            write_environment(
                layout.environment,
                buffer,
                point.time,
                point.frequency,
                point.temperature,
                point.gmin,
                point.program,
            );
            for index in 0..layout.sdt {
                let state = sdt.accepted(index);
                let base = variable::SDT + 3 * index;
                buffer[base] = state.accepted_time;
                buffer[base + 1] = state.accepted_input;
                buffer[base + 2] = state.accepted_integral;
            }
            for (index, seed) in seeds.iter().enumerate() {
                buffer[layout.seed(index)] = seed.binary64();
            }
            let status = self.shape.kernels.run(
                entry,
                Arrays {
                    nodes: point.nodes,
                    branches: point.branches,
                    parameters: &self.pool,
                    variables: &mut *buffer,
                    tables: Tables {
                        lookups: point.tables,
                        knots: &self.knots,
                    },
                },
            );
            match status {
                Err(RunError::Short) => {
                    record_kernel_decline(KernelDecline::Inputs);
                    None
                }
                status => {
                    if let History::Trial(states) = &mut sdt {
                        for &index in &self.shape.sdt {
                            if let Some(state) = states.get_mut(index) {
                                let slot = layout.sdt_trial(index);
                                state.trial_input = buffer[slot];
                                state.trial_integral = buffer[slot + 1];
                            }
                        }
                    }
                    Some(read(buffer, status.is_err()))
                }
            }
        })
    }

    /// Whether a call at `context` can take the short path: the kernels
    /// integrate nothing, so the inputs and the context variables are all
    /// they read, and `context` is the one they compute for.
    #[inline(always)]
    fn short(&self, context: &Context<'_>) -> bool {
        self.shape.layout.sdt == 0
            && context.expression_dialect == self.dialect
            && context.logarithm_domain() == self.domain
    }

    /// Run entry `entry` at `context` over `variables`, zero past the
    /// context variables the kernels read, which it writes first.
    #[inline(always)]
    fn run_short(
        &self,
        entry: usize,
        program: &CompiledExpr,
        context: &Context<'_>,
        variables: &mut [f64],
    ) -> Result<(), RunError> {
        write_environment(
            self.shape.layout.environment,
            variables,
            context.time,
            context.frequency,
            context.temperature,
            context.gmin,
            program,
        );
        self.shape.kernels.run(
            entry,
            Arrays {
                nodes: context.voltages,
                branches: context.currents,
                parameters: &self.pool,
                variables,
                tables: Tables {
                    lookups: &program.lookup_tables,
                    knots: &self.knots,
                },
            },
        )
    }

    /// [`ExpressionKernel::execute_raw`] when the call writes context
    /// variables or `sdt` state, or declines. Out of line, so the short path
    /// pays for none of its registers.
    #[inline(never)]
    fn execute_raw_general(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &mut [SdtState],
    ) -> Option<Value> {
        if !self.accepts(context.expression_dialect, context.logarithm_domain()) {
            return self
                .sibling(
                    program,
                    context.expression_dialect,
                    context.logarithm_domain(),
                )?
                .execute_raw(program, context, sdt);
        }
        let entry = self.entry(Entry::Value)?;
        let layout = *self.layout();
        let point = Self::point(program, context);
        self.run(
            entry,
            layout.value_variables(),
            &point,
            History::Trial(sdt),
            &[],
            |outputs, _| outputs[layout.value()],
        )
    }

    /// [`ExpressionKernel::linearize`] off the short path.
    #[inline(never)]
    fn linearize_general(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &mut [SdtState],
        node_partials: &mut [Value],
        branch_partials: &mut [Value],
    ) -> Option<Linearized> {
        let entry = self.entry(Entry::Linearize)?;
        let layout = *self.layout();
        if node_partials.len() != layout.nodes || branch_partials.len() != layout.branches {
            record_kernel_decline(KernelDecline::Inputs);
            return None;
        }
        if !self.accepts(context.expression_dialect, context.logarithm_domain()) {
            return self
                .sibling(
                    program,
                    context.expression_dialect,
                    context.logarithm_domain(),
                )?
                .linearize(program, context, sdt, node_partials, branch_partials);
        }
        let point = Self::point(program, context);
        self.run(
            entry,
            layout.linearize_variables(),
            &point,
            History::Trial(sdt),
            &[],
            |outputs, wide| linearized(&layout, outputs, wide, node_partials, branch_partials),
        )
    }

    /// [`ExpressionKernel::derivative`] along `seeds`, one rate per node
    /// input.
    fn direction(
        &self,
        context: &BehavioralDerivativeContext<'_>,
        seeds: &[Derivative],
    ) -> Option<Option<(Value, Derivative)>> {
        let entry = self.entry(Entry::Direction)?;
        let layout = *self.layout();
        if seeds.len() != layout.nodes {
            record_kernel_decline(KernelDecline::Inputs);
            return None;
        }
        if !seeds.iter().all(|seed| seed.regular().is_some()) {
            // A rate outside the ordinary doubles.
            record_kernel_decline(KernelDecline::Wide);
            return None;
        }
        if !self.accepts(context.expression_dialect, context.logarithm_domain) {
            return self
                .sibling(
                    context.program,
                    context.expression_dialect,
                    context.logarithm_domain,
                )?
                .direction(context, seeds);
        }
        let abandon = layout.direction_abandon;
        if abandon == Abandon::Always {
            return Some(None);
        }
        self.run(
            entry,
            layout.direction_variables(),
            &Self::derivative_point(context),
            History::Accepted(&[]),
            seeds,
            |outputs, wide| {
                if abandon == Abandon::AtRuntime && outputs[layout.abandon_flag()] != 0.0 {
                    return Some(None);
                }
                if wide {
                    record_kernel_decline(KernelDecline::Wide);
                    return None;
                }
                Some(Some((
                    outputs[layout.walked_value()],
                    Derivative::from(outputs[layout.partials()]),
                )))
            },
        )?
    }

    /// [`ExpressionKernel::physical`] on the kernel that compiles it.
    fn physical_derivatives(
        &self,
        context: &BehavioralDerivativeContext<'_>,
        derivatives: &mut [Option<Derivative>],
    ) -> Option<()> {
        let entry = self.entry(Entry::Physical)?;
        let layout = *self.layout();
        if derivatives.len() != layout.nodes + layout.branches + 1 {
            record_kernel_decline(KernelDecline::Inputs);
            return None;
        }
        if !self.accepts(context.expression_dialect, context.logarithm_domain) {
            record_kernel_decline(KernelDecline::Context);
            return None;
        }
        self.run(
            entry,
            layout.physical_variables(),
            &Self::derivative_point(context),
            History::Accepted(&[]),
            &[],
            |outputs, wide| {
                if wide {
                    record_kernel_decline(KernelDecline::Wide);
                    return None;
                }
                for (index, derivative) in derivatives.iter_mut().enumerate() {
                    let slot = layout.physical(index);
                    *derivative =
                        (outputs[slot] == 0.0).then(|| Derivative::from(outputs[slot + 1]));
                }
                Some(())
            },
        )?
    }

    fn derivative_point<'a>(context: &'a BehavioralDerivativeContext<'_>) -> Point<'a> {
        Point {
            nodes: context.node_values,
            branches: context.branch_values,
            time: context.time,
            frequency: context.frequency,
            temperature: context.temperature,
            gmin: context.gmin,
            program: context.program,
            tables: &context.program.lookup_tables,
        }
    }

    fn point<'a>(program: &'a CompiledExpr, context: &'a Context<'_>) -> Point<'a> {
        Point {
            nodes: context.voltages,
            branches: context.currents,
            time: context.time,
            frequency: context.frequency,
            temperature: context.temperature,
            gmin: context.gmin,
            program,
            tables: &program.lookup_tables,
        }
    }
}

impl ExpressionKernel for InstalledKernel {
    fn execute_raw(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &mut [SdtState],
    ) -> Option<Value> {
        let shape = &*self.shape;
        // The short call's variables are its output alone.
        if let Some(entry) = shape.entries[Entry::Value as usize]
            && self.short(context)
            && shape.layout.scratch[0] == 0
        {
            let mut variables = [0.0; variable::SDT + 1];
            return match self.run_short(entry, program, context, &mut variables) {
                Err(RunError::Short) => {
                    record_kernel_decline(KernelDecline::Inputs);
                    None
                }
                _ => Some(variables[variable::SDT]),
            };
        }
        self.execute_raw_general(program, context, sdt)
    }

    fn derivative(
        &self,
        context: &BehavioralDerivativeContext<'_>,
    ) -> Option<Option<(Value, Derivative)>> {
        let layout = *self.layout();
        let lane = match context.target {
            DerivativeTarget::Node(index) if index < layout.nodes => index,
            DerivativeTarget::Branch(index) if index < layout.branches => layout.nodes + index,
            DerivativeTarget::Node(_) | DerivativeTarget::Branch(_) => {
                // A target no input of the expression is; no linearization
                // asks for one.
                record_kernel_decline(KernelDecline::Inputs);
                return None;
            }
            DerivativeTarget::NodeDirection(seeds) => return self.direction(context, seeds),
            _ => {
                record_kernel_decline(KernelDecline::Family);
                return None;
            }
        };
        if !self.accepts(context.expression_dialect, context.logarithm_domain) {
            return self
                .sibling(
                    context.program,
                    context.expression_dialect,
                    context.logarithm_domain,
                )?
                .derivative(context);
        }
        let entry = self.entry(Entry::Linearize)?;
        if layout.abandon == Abandon::Always {
            return Some(None);
        }
        self.run(
            entry,
            layout.linearize_variables(),
            &Self::derivative_point(context),
            History::Accepted(&[]),
            &[],
            |outputs, wide| {
                if layout.abandon == Abandon::AtRuntime && outputs[layout.abandon_flag()] != 0.0 {
                    return Some(None);
                }
                if wide {
                    record_kernel_decline(KernelDecline::Wide);
                    return None;
                }
                Some(Some((
                    outputs[layout.walked_value()],
                    Derivative::from(outputs[layout.partials() + lane]),
                )))
            },
        )?
    }

    fn physical(
        &self,
        context: &BehavioralDerivativeContext<'_>,
        derivatives: &mut [Option<Derivative>],
    ) -> Option<()> {
        if !self.accepts(context.expression_dialect, context.logarithm_domain) {
            return self
                .sibling(
                    context.program,
                    context.expression_dialect,
                    context.logarithm_domain,
                )?
                .physical(context, derivatives);
        }
        let kernel = self.physical.get_or_init(|| {
            compile_physical(context.program, self.dialect, self.domain, self.cache_bytes)
                .map(Box::new)
        });
        let Some(kernel) = kernel else {
            record_kernel_decline(KernelDecline::Family);
            return None;
        };
        kernel.physical_derivatives(context, derivatives)
    }

    fn linearize(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &mut [SdtState],
        node_partials: &mut [Value],
        branch_partials: &mut [Value],
    ) -> Option<Linearized> {
        let shape = &*self.shape;
        let layout = &shape.layout;
        let count = layout.linearize_variables();
        if let Some(entry) = shape.entries[Entry::Linearize as usize]
            && count <= SHORT_VARIABLES
            && node_partials.len() == layout.nodes
            && branch_partials.len() == layout.branches
            && self.short(context)
        {
            let mut variables = [0.0; SHORT_VARIABLES];
            let variables = &mut variables[..count];
            return match self.run_short(entry, program, context, variables) {
                Err(RunError::Short) => {
                    record_kernel_decline(KernelDecline::Inputs);
                    None
                }
                status => Some(linearized(
                    layout,
                    variables,
                    status.is_err(),
                    node_partials,
                    branch_partials,
                )),
            };
        }
        self.linearize_general(program, context, sdt, node_partials, branch_partials)
    }

    fn rounding_bound(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &[SdtState],
    ) -> Option<Value> {
        let Some(rounding) = &self.rounding else {
            record_kernel_decline(KernelDecline::Family);
            return None;
        };
        if !self.accepts(context.expression_dialect, context.logarithm_domain()) {
            return self
                .sibling(
                    program,
                    context.expression_dialect,
                    context.logarithm_domain(),
                )?
                .rounding_bound(program, context, sdt);
        }
        let kernel = rounding.get_or_init(|| {
            compile_rounding(program, self.dialect, self.domain, self.cache_bytes).map(Box::new)
        });
        let Some(kernel) = kernel else {
            record_kernel_decline(KernelDecline::Family);
            return None;
        };
        kernel.bound(program, context, sdt)
    }

    fn time_jets(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        tape: &mut dyn JetTape,
    ) -> Option<(Value, Value)> {
        if context.expression_dialect != self.dialect {
            return self
                .sibling(program, context.expression_dialect, self.domain)?
                .time_jets(program, context, tape);
        }
        let domain = context.logarithm_domain();
        let place = match domain {
            LogarithmDomain::Guarded => 0,
            LogarithmDomain::Ieee => 1,
        };
        let kernel = self.jets[place].get_or_init(|| {
            compile_jets(program, self.dialect, domain, self.cache_bytes).map(Box::new)
        });
        let Some(kernel) = kernel else {
            record_kernel_decline(KernelDecline::Family);
            return None;
        };
        kernel.steps(program, context, tape)
    }

    fn time_taylor(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        derivatives: &mut [Value],
    ) -> Option<Option<Value>> {
        if context.expression_dialect != self.dialect {
            return self
                .sibling(program, context.expression_dialect, self.domain)?
                .time_taylor(program, context, derivatives);
        }
        let domain = context.logarithm_domain();
        let order = derivatives.len().checked_sub(1)?;
        let found = self.taylor.with(
            domain,
            order,
            || compile_taylor(program, self.dialect, domain, order, self.cache_bytes),
            |kernel| Some(kernel.taylor_run(program, context, derivatives)),
        );
        match found {
            Some(result) => result,
            None => {
                record_kernel_decline(KernelDecline::Family);
                None
            }
        }
    }
}

impl InstalledKernel {
    /// The rounding bound of `program`'s value at `context`, from `sdt`'s
    /// accepted history, by this kernel's own rounding entry.
    fn bound(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &[SdtState],
    ) -> Option<Value> {
        let entry = self.entry(Entry::Rounding)?;
        let layout = *self.layout();
        self.run(
            entry,
            layout.rounding_variables(),
            &Self::point(program, context),
            History::Accepted(sdt),
            &[],
            |outputs, _| {
                let (value, bound) = (outputs[layout.value()], outputs[layout.rounding_bound()]);
                // As the VM's walk: no bound for a value or a bound that is
                // not finite.
                (value.is_finite() && bound.is_finite()).then_some(bound)
            },
        )?
    }

    /// [`ExpressionKernel::time_taylor`] by this kernel's own Taylor entry.
    fn taylor_run(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        derivatives: &mut [Value],
    ) -> Option<Option<Value>> {
        let entry = self.entry(Entry::Taylor)?;
        let layout = *self.layout();
        self.run(
            entry,
            layout.taylor_variables(),
            &Self::point(program, context),
            History::Accepted(&[]),
            &[],
            |outputs, wide| {
                if wide || outputs[layout.taylor_flag()] != 0.0 {
                    return None;
                }
                for (order, derivative) in derivatives.iter_mut().enumerate() {
                    *derivative = outputs[layout.taylor_derivative(order)];
                }
                Some(outputs[layout.value()])
            },
        )
    }

    /// [`ExpressionKernel::time_jets`] by this kernel's own jets entry.
    fn steps(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        tape: &mut dyn JetTape,
    ) -> Option<(Value, Value)> {
        let entry = self.entry(Entry::Jets)?;
        let layout = *self.layout();
        with_jet_tape(tape, || {
            self.run(
                entry,
                layout.jets_variables(),
                &Self::point(program, context),
                History::Accepted(&[]),
                &[],
                |outputs, wide| {
                    if wide {
                        record_kernel_decline(KernelDecline::Wide);
                        return None;
                    }
                    Some((outputs[layout.jet_status()], outputs[layout.value()]))
                },
            )?
        })
    }
}

/// The linearization a call's `outputs` hold: its value, and its partials
/// copied into `node_partials` and `branch_partials` unless abandoned, or
/// unless a derivative went `wide`.
#[inline(always)]
fn linearized(
    layout: &Layout,
    outputs: &[f64],
    wide: bool,
    node_partials: &mut [Value],
    branch_partials: &mut [Value],
) -> Linearized {
    let value = outputs[layout.value()];
    let abandoned = match layout.abandon {
        Abandon::Never => false,
        Abandon::Always => true,
        Abandon::AtRuntime => outputs[layout.abandon_flag()] != 0.0,
    };
    let partials = if abandoned {
        Partials::Abandoned
    } else if wide {
        record_kernel_decline(KernelDecline::Wide);
        Partials::Wide
    } else {
        let lanes = &outputs[layout.partials()..];
        node_partials.copy_from_slice(&lanes[..layout.nodes]);
        branch_partials.copy_from_slice(&lanes[layout.nodes..layout.nodes + layout.branches]);
        Partials::Computed
    };
    Linearized { value, partials }
}

/// Where [`InstalledKernel::siblings`] keeps the kernel of `dialect` and
/// `domain`.
fn sibling_place(dialect: ExpressionDialect, domain: LogarithmDomain) -> usize {
    2 * usize::from(dialect == ExpressionDialect::Xyce)
        + usize::from(domain == LogarithmDomain::Ieee)
}
