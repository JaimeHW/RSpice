//! What a digital host evaluates outside its processes: a `$monitor`'s
//! arguments, an override's right-hand side, a transition's delay, an analog
//! event's operand, a waiting event expression, and a net's resolution
//! function.
//!
//! Each is a function of the plan that runs to its end where the host
//! stands. A build with a digital JIT compiles it with the plan's processes
//! and has no interpreter here to fall back to: a plan that does not compile
//! refuses the evaluation. The interpreter runs only in a build without a
//! JIT, and in a browser whose WebAssembly JIT did not qualify.

#[cfg(digital_kernels)]
use std::sync::Arc;

use super::cfg::CfgFunction;
use super::digital::{
    CanonicalDigitalPlan, CfgDigitalProcess, DigitalOverrideId, DigitalRealResolver,
    DigitalRoutineId,
};
use super::digital_eval::{
    DigitalClock, DigitalDeferredUpdate, DigitalDrive, DigitalEnvironment, DigitalEvalError,
    DigitalRealDrive, DigitalScalar,
};
#[cfg(any(not(digital_kernels), target_arch = "wasm32"))]
use super::digital_eval::{DigitalEvalScratch, Interpretation, interpret_evaluation};
use super::digital_value::FourStateValue;
use super::ids::{DigitalAnalogProbeId, DigitalProcessId, DigitalSignalId, ValueId};
#[cfg(digital_kernels)]
use crate::jit::digital::{DigitalKernelScratch, DigitalProgram};
use crate::time_scale::ModuleTimeScale;

/// Where a plan declares a function a host evaluates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DigitalSite {
    /// The function of the process with this index, run to its end.
    Process(usize),
    Observer(usize),
    Override(usize),
    Delay(usize),
    AnalogEvent(usize),
    Property(usize, usize),
    /// An event expression in a process's own function, by its value there.
    ProcessEvent(DigitalProcessId, ValueId),
    /// An event expression in a routine's function, by its value there.
    RoutineEvent(DigitalRoutineId, ValueId),
}

/// One function to run to its end.
pub(crate) struct DigitalEvaluation<'a> {
    /// What names its kernel; the interpreter runs `function` itself.
    #[cfg_attr(not(digital_kernels), allow(dead_code))]
    pub(crate) site: DigitalSite,
    pub(crate) plan: &'a CanonicalDigitalPlan,
    pub(crate) process: &'a CfgDigitalProcess,
    pub(crate) routine: Option<DigitalRoutineId>,
    pub(crate) function: &'a CfgFunction,
    pub(crate) time_scale: ModuleTimeScale,
    /// How many blocks it may enter, when it is known to need no more.
    pub(crate) step_limit: Option<usize>,
    /// The values of `function` the host reads.
    pub(crate) results: &'a [ValueId],
}

impl<'a> DigitalEvaluation<'a> {
    /// `evaluator`'s function, for `results`.
    fn of(
        site: DigitalSite,
        plan: &'a CanonicalDigitalPlan,
        evaluator: &'a CfgDigitalProcess,
        results: &'a [ValueId],
    ) -> Self {
        Self {
            site,
            plan,
            process: evaluator,
            routine: None,
            function: &evaluator.function,
            time_scale: evaluator.time_scale,
            step_limit: None,
            results,
        }
    }
}

/// The working set of a host's evaluations: storage, never state.
#[derive(Debug, Default, Clone)]
pub struct DigitalEvaluatorScratch {
    #[cfg(any(not(digital_kernels), target_arch = "wasm32"))]
    interpreter: DigitalEvalScratch,
    #[cfg(digital_kernels)]
    kernels: DigitalKernelScratch,
    values: Vec<DigitalScalar>,
}

/// How a host evaluates its plan's functions outside its processes.
#[derive(Debug, Clone)]
pub struct DigitalEvaluator {
    /// The plan compiled, or why it could not be.
    #[cfg(digital_kernels)]
    program: Result<Arc<DigitalProgram>, Arc<str>>,
}

impl DigitalEvaluator {
    /// An evaluator of `plan`'s functions. A plan its host has compiled is
    /// not compiled again.
    pub fn new(plan: &CanonicalDigitalPlan) -> Self {
        #[cfg(not(digital_kernels))]
        let _ = plan;
        Self {
            #[cfg(digital_kernels)]
            program: crate::jit::digital::compile(plan)
                .map_err(|error| Arc::from(error.to_string())),
        }
    }

    /// Run `evaluation` to its end, its frame's automatic variables lent in
    /// `slots`, and leave its results in the scratch's `values`. `false` when
    /// it stopped anywhere but at its end.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub(crate) fn evaluate(
        &self,
        evaluation: &DigitalEvaluation<'_>,
        environment: &mut dyn DigitalEnvironment,
        slots: &mut Vec<DigitalScalar>,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<bool, DigitalEvalError> {
        scratch.values.clear();
        #[cfg(digital_kernels)]
        {
            let program = self.program.as_ref().map_err(|detail| {
                DigitalEvalError::InvalidEventExpression {
                    value: ValueId::from(0usize),
                    detail: format!("the plan could not be compiled to machine code: {detail}"),
                }
            })?;
            #[cfg(target_arch = "wasm32")]
            if program.interpreted() {
                return interpret(evaluation, environment, slots, scratch);
            }
            program.evaluate(
                evaluation,
                environment,
                slots,
                &mut scratch.kernels,
                &mut scratch.values,
            )
        }
        #[cfg(not(digital_kernels))]
        interpret(evaluation, environment, slots, scratch)
    }

    /// [`Self::evaluate`] for one result, or `suspended` when the function
    /// stops anywhere but at its end.
    #[cfg_attr(feature = "vm-census", track_caller)]
    fn value(
        &self,
        evaluation: &DigitalEvaluation<'_>,
        environment: &mut dyn DigitalEnvironment,
        scratch: &mut DigitalEvaluatorScratch,
        suspended: impl FnOnce() -> DigitalEvalError,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        if !self.evaluate(evaluation, environment, &mut Vec::new(), scratch)? {
            return Err(suspended());
        }
        Ok(scratch.values.pop().expect("an evaluation's one result"))
    }

    /// Sample a timing condition's synthetic continuous driver. The caller
    /// captures its single drive in a read-only view of the edge. The driver
    /// may end or suspend waiting for its inputs after issuing that drive.
    pub fn sample_timing_driver<E: DigitalEnvironment>(
        &self,
        plan: &CanonicalDigitalPlan,
        process: DigitalProcessId,
        environment: &mut E,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<(), DigitalEvalError> {
        sealed(plan)?;
        let site = DigitalSite::Process(usize::from(process));
        let process = plan
            .process(process)
            .ok_or(DigitalEvalError::ProcessNotInPlan(process))?;
        let evaluation = DigitalEvaluation::of(site, plan, process, &[]);
        self.evaluate(&evaluation, environment, &mut Vec::new(), scratch)
            .map(|_| ())
    }

    /// Run a `$strobe`/`$monitor` argument function (IEEE 1364-2005 sections
    /// 17.1.2 and 17.1.3): evaluate the arguments now, in the monitor region,
    /// and hand them to the environment through the site's own task call.
    ///
    /// The function reads only signals and never suspends, so it runs outside
    /// any activation of the process it belongs to; that process supplies its
    /// module's time unit to `$time` and `%t`.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn run_observer<E: DigitalEnvironment>(
        &self,
        plan: &CanonicalDigitalPlan,
        observer: usize,
        environment: &mut E,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<(), DigitalEvalError> {
        sealed(plan)?;
        let invalid = || DigitalEvalError::InvalidSystemCall(ValueId::from(0usize));
        let site = DigitalSite::Observer(observer);
        let observer = plan.observers.get(observer).ok_or_else(invalid)?;
        let process = plan
            .process(observer.process)
            .ok_or(DigitalEvalError::ProcessNotInPlan(observer.process))?;
        let evaluation = DigitalEvaluation {
            function: &observer.function,
            step_limit: super::digital_eval::observer_step_limit(plan, &observer.function),
            ..DigitalEvaluation::of(site, plan, process, &[])
        };
        if self.evaluate(&evaluation, environment, &mut Vec::new(), scratch)? {
            Ok(())
        } else {
            Err(invalid())
        }
    }

    /// Evaluate the right-hand side of the `force` or procedural `assign`
    /// statement `site` (IEEE 1364-2005 section 9.3) against the
    /// environment's current signal values.
    ///
    /// The value is the targets' total width, or a real for a real target.
    /// The function only reads (the plan validator holds it to that), so
    /// evaluating it has no effect but the value.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn override_value<E: DigitalEnvironment>(
        &self,
        plan: &CanonicalDigitalPlan,
        site: DigitalOverrideId,
        environment: &mut E,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        sealed(plan)?;
        let unavailable = |detail: &str| DigitalEvalError::OverrideUnavailable {
            site,
            detail: detail.into(),
        };
        let value = plan
            .overrides
            .get(site.index())
            .and_then(|entry| entry.value.as_ref())
            .ok_or_else(|| unavailable("the plan declares no right-hand side for it"))?;
        let results = [value.result];
        let evaluation = DigitalEvaluation::of(
            DigitalSite::Override(site.index()),
            plan,
            &value.evaluator,
            &results,
        );
        self.value(&evaluation, environment, scratch, || {
            unavailable("its right-hand side suspended")
        })
    }

    /// Read a distributed delay only on an input transition. Its result is a
    /// snapshot. Subsequent edits of the operands cannot retime a pending
    /// edge.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn transition_delay<E: DigitalEnvironment>(
        &self,
        plan: &CanonicalDigitalPlan,
        index: u32,
        environment: &mut E,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<[u64; 3], DigitalEvalError> {
        sealed(plan)?;
        let invalid = |value, delay, detail| DigitalEvalError::InvalidDelay {
            value,
            delay,
            detail,
        };
        let site = plan.delays.expressions.get(index as usize).ok_or_else(|| {
            invalid(
                ValueId::from(0usize),
                index.to_string(),
                "undeclared transition delay",
            )
        })?;
        let evaluation = DigitalEvaluation::of(
            DigitalSite::Delay(index as usize),
            plan,
            &site.evaluator,
            &site.components,
        );
        if !self.evaluate(&evaluation, environment, &mut Vec::new(), scratch)? {
            return Err(invalid(
                site.components[0],
                index.to_string(),
                "transition delay evaluation suspended",
            ));
        }
        let mut ticks = [0; 3];
        for ((&id, value), slot) in site.components.iter().zip(&scratch.values).zip(&mut ticks) {
            let DigitalScalar::FourState(value) = value else {
                return Err(DigitalEvalError::ValueTypeMismatch(id));
            };
            *slot = value.to_u64().ok_or_else(|| {
                invalid(
                    id,
                    value.spelling(),
                    "transition delay exceeds the scheduler time range",
                )
            })?;
        }
        if site.components.len() == 1 {
            ticks[1] = ticks[0];
        }
        if site.components.len() < 3 {
            ticks[2] = ticks[0].min(ticks[1]);
        }
        Ok(ticks)
    }

    /// Evaluate a pure predicate with the preponed values captured by
    /// the host. The sampled read set is validated before sealing the plan.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn sampled_expression(
        &self,
        plan: &CanonicalDigitalPlan,
        property: usize,
        operand: usize,
        read: &dyn Fn(DigitalSignalId) -> Option<FourStateValue>,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<crate::four_state::FourStateBit, DigitalEvalError> {
        use crate::four_state::FourStateBit;
        sealed(plan)?;
        let invalid = |value| DigitalEvalError::InvalidEventExpression {
            value,
            detail: "invalid sampled assertion expression".into(),
        };
        let value = plan
            .properties
            .get(property)
            .and_then(|p| p.expressions.get(operand))
            .ok_or_else(|| invalid(ValueId::from(0usize)))?;
        let results = [value.result];
        let evaluation = DigitalEvaluation::of(
            DigitalSite::Property(property, operand),
            plan,
            &value.evaluator,
            &results,
        );
        let mut inputs = super::digital_eval::ReadOnlyEnvironment {
            read: Some(read),
            wrote: false,
        };
        let result = self.value(&evaluation, &mut inputs, scratch, || invalid(value.result))?;
        if inputs.wrote {
            return Err(invalid(value.result));
        }
        match result {
            DigitalScalar::FourState(bits) => Ok(super::digital_value::truth(&bits)),
            DigitalScalar::Integer(0) => Ok(FourStateBit::Zero),
            DigitalScalar::Integer(_) => Ok(FourStateBit::One),
            _ => Err(invalid(value.result)),
        }
    }

    /// Evaluate a plan's pure analog event operand without running any
    /// process.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn analog_event<E: DigitalEnvironment>(
        &self,
        plan: &CanonicalDigitalPlan,
        index: usize,
        environment: &mut E,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        sealed(plan)?;
        let value = &plan.analog_event_expressions[index].value;
        let results = [value.result];
        let evaluation = DigitalEvaluation::of(
            DigitalSite::AnalogEvent(index),
            plan,
            &value.evaluator,
            &results,
        );
        self.value(&evaluation, environment, scratch, || {
            DigitalEvalError::InvalidEventExpression {
                value: value.result,
                detail: "analog event operand suspended".into(),
            }
        })
    }

    /// An event expression's value where its thread waits, that thread's
    /// automatic variables lent in `slots`.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub(crate) fn event(
        &self,
        evaluation: &DigitalEvaluation<'_>,
        environment: &mut dyn DigitalEnvironment,
        slots: &mut Vec<DigitalScalar>,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        if self.evaluate(evaluation, environment, slots, scratch)? {
            Ok(scratch.values.pop().expect("an evaluation's one result"))
        } else {
            Err(DigitalEvalError::InvalidEventExpression {
                value: evaluation.results[0],
                detail: "a waiting event expression suspended".into(),
            })
        }
    }
}

/// [`DigitalEvaluator::evaluate`] where nothing is compiled.
#[cfg(any(not(digital_kernels), target_arch = "wasm32"))]
#[cfg_attr(feature = "vm-census", track_caller)]
fn interpret(
    evaluation: &DigitalEvaluation<'_>,
    environment: &mut dyn DigitalEnvironment,
    slots: &mut Vec<DigitalScalar>,
    scratch: &mut DigitalEvaluatorScratch,
) -> Result<bool, DigitalEvalError> {
    interpret_evaluation(
        evaluation,
        Interpretation::Simulation,
        environment,
        slots,
        &mut scratch.interpreter,
        &mut scratch.values,
    )
}

fn sealed(plan: &CanonicalDigitalPlan) -> Result<(), DigitalEvalError> {
    if plan.content_identity == [0; 32] {
        return Err(DigitalEvalError::UnsealedPlan);
    }
    Ok(())
}

/// A real nettype's resolution function, made ready to run (IEEE 1800-2017
/// section 6.6.7).
///
/// Built once per function and kept by the host, because what running it
/// needs — a plan holding its routines and its entry, compiled — is the same
/// on every call, and a net resolved at every settle cannot afford to build
/// it again. Only the driver values and the working set change from call to
/// call.
pub struct RealResolverRuntime {
    name: smol_str::SmolStr,
    plan: CanonicalDigitalPlan,
    evaluator: DigitalEvaluator,
    result: [ValueId; 1],
}

impl RealResolverRuntime {
    /// Prepare `resolver` to be called.
    pub fn new(resolver: &DigitalRealResolver) -> Self {
        let mut plan = CanonicalDigitalPlan {
            scopes: resolver.scopes.clone(),
            routines: resolver.routines.clone(),
            processes: vec![CfgDigitalProcess {
                time_scale: Default::default(),
                id: 0usize.into(),
                kind: super::digital::DigitalProcessKind::Initial,
                function: resolver.function.clone(),
                static_sensitivity: None,
                span: resolver.span,
                origin: None,
            }],
            ..Default::default()
        };
        // The design's plan validated the function. An identity lets every
        // host of the design share one compile of it; a plan too large to
        // have one is compiled for this host alone.
        plan.content_identity = plan.compute_identity().unwrap_or_default();
        Self {
            name: resolver.name.clone(),
            evaluator: DigitalEvaluator::new(&plan),
            plan,
            result: [resolver.result],
        }
    }

    /// The function's name as its author wrote it, for a message about a
    /// call that failed.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Call the function over the values of one net's drivers.
    ///
    /// The same execution budget applies to real and packed functions.
    /// Exhausting it fails the run before a caller can observe a fallback.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn resolve(
        &self,
        drivers: &[f64],
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<f64, DigitalEvalError> {
        let environment = ResolutionEnvironment {
            drivers: ResolverInputs::Real(drivers),
            wrote: false,
        };
        match self.evaluate(environment, scratch)? {
            DigitalScalar::Real(value) => Ok(value),
            other => Err(self.wrong_type("real", other)),
        }
    }

    /// Read integral contributions lazily from their contiguous span. No
    /// temporary array or floating point conversion is needed per call.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn resolve_packed(
        &self,
        count: usize,
        read: &dyn Fn(Option<usize>) -> FourStateValue,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<FourStateValue, DigitalEvalError> {
        let environment = ResolutionEnvironment {
            drivers: ResolverInputs::Packed { count, read },
            wrote: false,
        };
        match self.evaluate(environment, scratch)? {
            DigitalScalar::FourState(value) => Ok(value),
            other => Err(self.wrong_type("packed", other)),
        }
    }

    fn wrong_type(&self, expected: &str, value: DigitalScalar) -> DigitalEvalError {
        DigitalEvalError::InvalidEventExpression {
            value: self.result[0],
            detail: format!("expected a {expected} resolution result, got {value:?}"),
        }
    }

    #[cfg_attr(feature = "vm-census", track_caller)]
    fn evaluate(
        &self,
        mut environment: ResolutionEnvironment<'_>,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        let mut evaluation = DigitalEvaluation::of(
            DigitalSite::Process(0),
            &self.plan,
            &self.plan.processes[0],
            &self.result,
        );
        // A resolver runs synchronously during a store update, even with
        // no processes scheduled. Allow a long fixed computation plus a
        // linear pass over drivers, with a hard ceiling for runaway loops.
        const BASE: usize = 1 << 18;
        const PER_DRIVER: usize = 128;
        const MAX: usize = 1 << 24;
        let work = environment
            .resolution_driver_count()
            .saturating_mul(PER_DRIVER);
        evaluation.step_limit = Some(BASE.saturating_add(work).min(MAX));
        let refuse = |detail: String| DigitalEvalError::InvalidEventExpression {
            value: self.result[0],
            detail,
        };
        let effects = || refuse("a resolution function must finish without runtime effects".into());
        let value = self
            .evaluator
            .value(&evaluation, &mut environment, scratch, effects)?;
        if environment.wrote {
            return Err(effects());
        }
        Ok(value)
    }
}

enum ResolverInputs<'d> {
    Real(&'d [f64]),
    Packed {
        count: usize,
        read: &'d dyn Fn(Option<usize>) -> FourStateValue,
    },
}

struct ResolutionEnvironment<'d> {
    drivers: ResolverInputs<'d>,
    wrote: bool,
}

impl DigitalEnvironment for ResolutionEnvironment<'_> {
    fn resolution_driver_count(&self) -> usize {
        match self.drivers {
            ResolverInputs::Real(drivers) => drivers.len(),
            ResolverInputs::Packed { count, .. } => count,
        }
    }
    fn resolution_driver_value(&self, index: Option<usize>) -> DigitalScalar {
        match self.drivers {
            ResolverInputs::Real(drivers) => {
                DigitalScalar::Real(index.and_then(|i| drivers.get(i)).copied().unwrap_or(0.0))
            }
            ResolverInputs::Packed { read, .. } => DigitalScalar::FourState(read(index)),
        }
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
