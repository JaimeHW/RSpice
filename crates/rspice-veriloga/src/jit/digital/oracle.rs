//! The differential oracle: every activation run twice, compiled and
//! interpreted, and refused unless the two agree exactly.
//!
//! The compiled kernel runs against the real environment while a journal
//! records every question it asks and every effect it has, with the answers
//! it got. The interpreter then runs the same activation against the journal
//! alone: each call it makes must be the next one recorded, with identical
//! operands, and is answered with the recorded result. At the end the
//! journal must be used up and the two outcomes — suspension, resume state,
//! finish, halt, fork, disable or error — must be identical.
//!
//! So a difference in any value either executor computes shows up at the
//! first place it becomes observable: a write, a system task's arguments, a
//! wait's operands, a resume state. Only the compiled path touches the real
//! environment, so the run goes on exactly as a compiled run would.

use std::cell::{Cell, RefCell};
use std::fmt::Debug;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::canonical_ir::digital::{
    CanonicalDigitalPlan, CfgDigitalProcess, DigitalDriverQuery, DigitalOverrideId,
    DigitalSystemCallId,
};
use crate::canonical_ir::digital_eval::{
    DigitalClock, DigitalDeferredUpdate, DigitalDrive, DigitalEnvironment, DigitalEvalError,
    DigitalEvalScratch, DigitalFunctionOutcome, DigitalProcessOutcome, DigitalRealDrive,
    DigitalResumeState, DigitalScalar, DigitalTaskOutcome, Interpretation, interpret_evaluation,
    resume_interpreted, start_interpreted,
};
use crate::canonical_ir::digital_evaluator::DigitalEvaluation;
use crate::canonical_ir::digital_value::FourStateValue;
use crate::canonical_ir::ids::{DigitalAnalogProbeId, DigitalSignalId};

use super::runtime::{DigitalKernelScratch, DigitalProgram, Start};

thread_local! {
    #[cfg(test)]
    static COMPARISONS: Cell<usize> = const { Cell::new(0) };
    #[cfg(all(test, feature = "digital-oracle-a64", not(feature = "digital-oracle-wasm")))]
    pub(super) static EMULATED: Cell<usize> = const { Cell::new(0) };
    #[cfg(all(test, feature = "digital-oracle-wasm"))]
    pub(super) static WASMI: Cell<usize> = const { Cell::new(0) };

    /// The answers the run's abort hook gave the compiled kernel, in order,
    /// while it runs under the oracle.
    static ABORTS: RefCell<Option<Vec<bool>>> = const { RefCell::new(None) };
}

/// Record the abort hook's answer to a compiled kernel's poll.
pub(crate) fn note_abort(aborted: bool) {
    ABORTS.with(|aborts| {
        if let Some(aborts) = aborts.borrow_mut().as_mut() {
            aborts.push(aborted);
        }
    });
}

/// One environment call and what it answered.
#[derive(Debug, Clone)]
enum Call {
    WriteForkSlot(u32, DigitalScalar, Result<(), DigitalEvalError>),
    ReadClock(Option<DigitalClock>),
    ClockingTriggered(DigitalSignalId, bool),
    StageStaticInitializers(bool),
    ReadSignal(DigitalSignalId, Option<FourStateValue>),
    WriteSignal(DigitalSignalId, FourStateValue),
    DeferUpdate(DigitalDeferredUpdate),
    WriteRealSignal(DigitalSignalId, u64),
    ReadRealSignal(DigitalSignalId, Option<f64>),
    ReadAnalogPotential(DigitalAnalogProbeId, Option<f64>),
    DriverQuery(
        DigitalSignalId,
        DigitalDriverQuery,
        Option<u64>,
        Result<FourStateValue, String>,
    ),
    ReadAnalogFlow(DigitalAnalogProbeId, Option<f64>),
    ReadAnalogVariable(DigitalAnalogProbeId, Option<f64>),
    ResolutionDrivers(Vec<f64>),
    ResolutionCount(usize),
    ResolutionDriver(Option<usize>, DigitalScalar),
    DriveRealSignal(DigitalRealDrive),
    DriveSignal(DigitalDrive),
    SystemTask(
        DigitalSystemCallId,
        Vec<DigitalScalar>,
        Result<DigitalTaskOutcome, DigitalEvalError>,
    ),
    SystemFunction(
        DigitalSystemCallId,
        Vec<DigitalScalar>,
        Result<DigitalFunctionOutcome, DigitalEvalError>,
    ),
    ProceduralOverride(DigitalOverrideId, Result<(), DigitalEvalError>),
}

/// Equal, or printed identically: a NaN is the same NaN.
fn same<T: Debug + PartialEq>(left: &T, right: &T) -> bool {
    left == right || format!("{left:?}") == format!("{right:?}")
}

/// The real environment, with every call written down.
struct Recording<'a, E: ?Sized> {
    inner: &'a mut E,
    journal: RefCell<Vec<Call>>,
}

impl<E: DigitalEnvironment + ?Sized> Recording<'_, E> {
    fn note(&self, call: Call) {
        self.journal.borrow_mut().push(call);
    }
}

impl<E: DigitalEnvironment + ?Sized> DigitalEnvironment for Recording<'_, E> {
    fn stage_static_initializers(&self) -> bool {
        let answer = self.inner.stage_static_initializers();
        self.note(Call::StageStaticInitializers(answer));
        answer
    }
    fn write_fork_slot(
        &mut self,
        slot: u32,
        value: &DigitalScalar,
    ) -> Result<(), DigitalEvalError> {
        let answer = self.inner.write_fork_slot(slot, value);
        self.note(Call::WriteForkSlot(slot, value.clone(), answer.clone()));
        answer
    }
    fn read_clock(&self) -> Option<DigitalClock> {
        let answer = self.inner.read_clock();
        self.note(Call::ReadClock(answer));
        answer
    }
    fn clocking_triggered(&self, signal: DigitalSignalId) -> bool {
        let answer = self.inner.clocking_triggered(signal);
        self.note(Call::ClockingTriggered(signal, answer));
        answer
    }
    fn read_signal(&self, signal: DigitalSignalId) -> Option<FourStateValue> {
        let answer = self.inner.read_signal(signal);
        self.note(Call::ReadSignal(signal, answer.clone()));
        answer
    }
    fn write_signal(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        self.note(Call::WriteSignal(signal, value.clone()));
        self.inner.write_signal(signal, value);
    }
    fn defer_update(&mut self, update: DigitalDeferredUpdate) {
        self.note(Call::DeferUpdate(update.clone()));
        self.inner.defer_update(update);
    }
    fn write_real_signal(&mut self, signal: DigitalSignalId, value: f64) {
        self.note(Call::WriteRealSignal(signal, value.to_bits()));
        self.inner.write_real_signal(signal, value);
    }
    fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64> {
        let answer = self.inner.read_real_signal(signal);
        self.note(Call::ReadRealSignal(signal, answer));
        answer
    }
    fn read_analog_potential(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        let answer = self.inner.read_analog_potential(probe);
        self.note(Call::ReadAnalogPotential(probe, answer));
        answer
    }
    fn driver_query(
        &self,
        port: DigitalSignalId,
        query: DigitalDriverQuery,
        index: Option<u64>,
    ) -> Result<FourStateValue, String> {
        let answer = self.inner.driver_query(port, query, index);
        self.note(Call::DriverQuery(port, query, index, answer.clone()));
        answer
    }
    fn read_analog_flow(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        let answer = self.inner.read_analog_flow(probe);
        self.note(Call::ReadAnalogFlow(probe, answer));
        answer
    }
    fn read_analog_variable(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        let answer = self.inner.read_analog_variable(probe);
        self.note(Call::ReadAnalogVariable(probe, answer));
        answer
    }
    fn resolution_drivers(&self) -> &[f64] {
        let answer = self.inner.resolution_drivers();
        self.note(Call::ResolutionDrivers(answer.to_vec()));
        answer
    }
    fn resolution_driver_count(&self) -> usize {
        let count = self.inner.resolution_driver_count();
        self.note(Call::ResolutionCount(count));
        count
    }
    fn resolution_driver_value(&self, index: Option<usize>) -> DigitalScalar {
        let value = self.inner.resolution_driver_value(index);
        self.note(Call::ResolutionDriver(index, value.clone()));
        value
    }
    fn drive_real_signal(&mut self, drive: DigitalRealDrive) {
        self.note(Call::DriveRealSignal(drive.clone()));
        self.inner.drive_real_signal(drive);
    }
    fn drive_signal(&mut self, drive: DigitalDrive) {
        self.note(Call::DriveSignal(drive.clone()));
        self.inner.drive_signal(drive);
    }
    fn system_task(
        &mut self,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalTaskOutcome, DigitalEvalError> {
        let answer = self.inner.system_task(site, args);
        self.note(Call::SystemTask(site, args.to_vec(), answer.clone()));
        answer
    }
    fn system_function(
        &mut self,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalFunctionOutcome, DigitalEvalError> {
        let answer = self.inner.system_function(site, args);
        self.note(Call::SystemFunction(site, args.to_vec(), answer.clone()));
        answer
    }
    fn procedural_override(&mut self, site: DigitalOverrideId) -> Result<(), DigitalEvalError> {
        let answer = self.inner.procedural_override(site);
        self.note(Call::ProceduralOverride(site, answer.clone()));
        answer
    }
}

/// The journal, answering the interpreter.
struct Replay {
    journal: Vec<Call>,
    next: Cell<usize>,
    process: String,
}

impl Replay {
    fn take(&self, asked: &str) -> &Call {
        let index = self.next.get();
        let Some(call) = self.journal.get(index) else {
            panic!(
                "digital oracle: {}: the interpreter made call {index} ({asked}) after the \
                 compiled kernel's last",
                self.process
            );
        };
        self.next.set(index + 1);
        call
    }

    fn diverged(&self, asked: impl Debug) -> ! {
        let index = self.next.get() - 1;
        panic!(
            "digital oracle: {}: call {index} differs\n  compiled:    {:?}\n  interpreted: {asked:?}",
            self.process, self.journal[index]
        );
    }
}

impl DigitalEnvironment for Replay {
    fn stage_static_initializers(&self) -> bool {
        match self.take("stage_static_initializers") {
            Call::StageStaticInitializers(answer) => *answer,
            _ => self.diverged("stage_static_initializers"),
        }
    }
    fn write_fork_slot(
        &mut self,
        slot: u32,
        value: &DigitalScalar,
    ) -> Result<(), DigitalEvalError> {
        match self.take("write_fork_slot") {
            Call::WriteForkSlot(asked, written, answer)
                if *asked == slot && same(written, value) =>
            {
                answer.clone()
            }
            _ => self.diverged(("write_fork_slot", slot, value)),
        }
    }
    fn read_clock(&self) -> Option<DigitalClock> {
        match self.take("read_clock") {
            Call::ReadClock(answer) => *answer,
            _ => self.diverged("read_clock"),
        }
    }
    fn clocking_triggered(&self, signal: DigitalSignalId) -> bool {
        match self.take("clocking_triggered") {
            Call::ClockingTriggered(asked, answer) if *asked == signal => *answer,
            _ => self.diverged(("clocking_triggered", signal)),
        }
    }
    fn read_signal(&self, signal: DigitalSignalId) -> Option<FourStateValue> {
        match self.take("read_signal") {
            Call::ReadSignal(asked, answer) if *asked == signal => answer.clone(),
            _ => self.diverged(("read_signal", signal)),
        }
    }
    fn write_signal(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        match self.take("write_signal") {
            Call::WriteSignal(asked, written) if *asked == signal && *written == value => {}
            _ => self.diverged(("write_signal", signal, value)),
        }
    }
    fn defer_update(&mut self, update: DigitalDeferredUpdate) {
        match self.take("defer_update") {
            Call::DeferUpdate(deferred) if same(deferred, &update) => {}
            _ => self.diverged(("defer_update", update)),
        }
    }
    fn write_real_signal(&mut self, signal: DigitalSignalId, value: f64) {
        match self.take("write_real_signal") {
            Call::WriteRealSignal(asked, bits) if *asked == signal && *bits == value.to_bits() => {}
            _ => self.diverged(("write_real_signal", signal, value)),
        }
    }
    fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64> {
        match self.take("read_real_signal") {
            Call::ReadRealSignal(asked, answer) if *asked == signal => *answer,
            _ => self.diverged(("read_real_signal", signal)),
        }
    }
    fn read_analog_potential(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        match self.take("read_analog_potential") {
            Call::ReadAnalogPotential(asked, answer) if *asked == probe => *answer,
            _ => self.diverged(("read_analog_potential", probe)),
        }
    }
    fn driver_query(
        &self,
        port: DigitalSignalId,
        query: DigitalDriverQuery,
        index: Option<u64>,
    ) -> Result<FourStateValue, String> {
        match self.take("driver_query") {
            Call::DriverQuery(asked, kind, at, answer)
                if *asked == port && *kind == query && *at == index =>
            {
                answer.clone()
            }
            _ => self.diverged(("driver_query", port, query, index)),
        }
    }
    fn read_analog_flow(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        match self.take("read_analog_flow") {
            Call::ReadAnalogFlow(asked, answer) if *asked == probe => *answer,
            _ => self.diverged(("read_analog_flow", probe)),
        }
    }
    fn read_analog_variable(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        match self.take("read_analog_variable") {
            Call::ReadAnalogVariable(asked, answer) if *asked == probe => *answer,
            _ => self.diverged(("read_analog_variable", probe)),
        }
    }
    fn resolution_drivers(&self) -> &[f64] {
        match self.take("resolution_drivers") {
            Call::ResolutionDrivers(answer) => answer,
            _ => self.diverged("resolution_drivers"),
        }
    }
    fn resolution_driver_count(&self) -> usize {
        match self.take("resolution_driver_count") {
            Call::ResolutionCount(count) => *count,
            _ => self.diverged("resolution_driver_count"),
        }
    }
    fn resolution_driver_value(&self, index: Option<usize>) -> DigitalScalar {
        match self.take("resolution_driver_value") {
            Call::ResolutionDriver(asked, value) if *asked == index => value.clone(),
            _ => self.diverged(("resolution_driver_value", index)),
        }
    }
    fn drive_real_signal(&mut self, drive: DigitalRealDrive) {
        match self.take("drive_real_signal") {
            Call::DriveRealSignal(driven) if same(driven, &drive) => {}
            _ => self.diverged(("drive_real_signal", drive)),
        }
    }
    fn drive_signal(&mut self, drive: DigitalDrive) {
        match self.take("drive_signal") {
            Call::DriveSignal(driven) if *driven == drive => {}
            _ => self.diverged(("drive_signal", drive)),
        }
    }
    fn system_task(
        &mut self,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalTaskOutcome, DigitalEvalError> {
        match self.take("system_task") {
            Call::SystemTask(asked, given, answer)
                if *asked == site && same(&given.as_slice(), &args) =>
            {
                answer.clone()
            }
            _ => self.diverged(("system_task", site, args)),
        }
    }
    fn system_function(
        &mut self,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalFunctionOutcome, DigitalEvalError> {
        match self.take("system_function") {
            Call::SystemFunction(asked, given, answer)
                if *asked == site && same(&given.as_slice(), &args) =>
            {
                answer.clone()
            }
            _ => self.diverged(("system_function", site, args)),
        }
    }
    fn procedural_override(&mut self, site: DigitalOverrideId) -> Result<(), DigitalEvalError> {
        match self.take("procedural_override") {
            Call::ProceduralOverride(asked, answer) if *asked == site => answer.clone(),
            _ => self.diverged(("procedural_override", site)),
        }
    }
}

/// Where the activation starts, for both executors.
pub(crate) enum Begin {
    Entry,
    Resume(DigitalResumeState),
}

/// Run one activation compiled against `environment` and interpreted against
/// the journal, and answer the compiled outcome once the two agree.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run<E: DigitalEnvironment + ?Sized>(
    program: &DigitalProgram,
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    begin: Begin,
    environment: &mut E,
    kernel: &mut DigitalKernelScratch,
    interpreter: &mut DigitalEvalScratch,
    step_limit: Option<usize>,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    compare(
        format!("process {} ({:?})", usize::from(process.id), process.kind),
        environment,
        |recording| {
            let start = match &begin {
                Begin::Entry => Start::Entry,
                Begin::Resume(state) => Start::Resume(state.clone()),
            };
            program.run_unchecked(plan, process, start, recording, kernel, step_limit)
        },
        |replay| match &begin {
            Begin::Entry => start_interpreted(plan, process, replay, interpreter, step_limit),
            Begin::Resume(state) => resume_interpreted(
                plan,
                process,
                state.clone(),
                replay,
                interpreter,
                step_limit,
            ),
        },
    )
}

/// [`DigitalProgram::evaluate`], compiled against `environment` and
/// interpreted against the journal, once the two agree on what they answer
/// and on what they leave in `values`.
pub(crate) fn evaluate(
    program: &DigitalProgram,
    evaluation: &DigitalEvaluation<'_>,
    environment: &mut dyn DigitalEnvironment,
    slots: &mut Vec<DigitalScalar>,
    kernel: &mut DigitalKernelScratch,
    values: &mut Vec<DigitalScalar>,
) -> Result<bool, DigitalEvalError> {
    let mut replayed_slots = slots.clone();
    let (finished, _) = compare(
        format!("{:?}", evaluation.site),
        environment,
        |recording| {
            let finished =
                program.evaluate_unchecked(evaluation, recording, slots, kernel, values)?;
            Ok((finished, values.clone()))
        },
        |replay| {
            let mut values = Vec::new();
            let finished = interpret_evaluation(
                evaluation,
                Interpretation::Simulation,
                replay,
                &mut replayed_slots,
                &mut DigitalEvalScratch::new(),
                &mut values,
            )?;
            Ok((finished, values))
        },
    )?;
    Ok(finished)
}

/// Run `compiled` against `environment` and `interpreted` against the journal
/// of what the first asked it, and answer the compiled outcome once the two
/// agree. `label` names what ran.
fn compare<E: DigitalEnvironment + ?Sized, T: Debug + PartialEq>(
    label: String,
    environment: &mut E,
    compiled: impl FnOnce(&mut Recording<'_, E>) -> T,
    interpreted: impl FnOnce(&mut Replay) -> T,
) -> T {
    let mut recording = Recording {
        inner: environment,
        journal: RefCell::new(Vec::new()),
    };
    // The run's abort hook is the environment too: it may count its polls.
    let outer = ABORTS.with(|aborts| aborts.replace(Some(Vec::new())));
    let compiled = compiled(&mut recording);
    let mut replay = Replay {
        journal: recording.journal.into_inner(),
        next: Cell::new(0),
        process: label,
    };
    let aborts = ABORTS
        .with(|aborts| aborts.replace(outer))
        .unwrap_or_default();
    let polled = AtomicUsize::new(0);
    let answer = || {
        let poll = polled.fetch_add(1, Ordering::Relaxed);
        aborts.get(poll).copied().unwrap_or(false)
    };
    let interpreted =
        rspice_veriloga_runtime::loop_abort::with_hook(&answer, || interpreted(&mut replay));
    if polled.load(Ordering::Relaxed) != aborts.len() {
        panic!(
            "digital oracle: {}: the compiled kernel polled the run's abort {} times and the \
             interpreter {}",
            replay.process,
            aborts.len(),
            polled.load(Ordering::Relaxed)
        );
    }
    if replay.next.get() != replay.journal.len() {
        panic!(
            "digital oracle: {}: the compiled kernel made {} calls and the interpreter {}; the \
             first it did not make: {:?}",
            replay.process,
            replay.journal.len(),
            replay.next.get(),
            replay.journal[replay.next.get()]
        );
    }
    if !same(&compiled, &interpreted) {
        panic!(
            "digital oracle: {}: outcomes differ\n  compiled:    {compiled:?}\n  interpreted: \
             {interpreted:?}",
            replay.process
        );
    }
    #[cfg(test)]
    COMPARISONS.set(COMPARISONS.get() + 1);
    compiled
}

#[cfg(test)]
fn expected_write() -> Replay {
    Replay {
        journal: vec![Call::WriteSignal(
            DigitalSignalId::from(0usize),
            FourStateValue::from_u64(1, 1),
        )],
        next: Cell::new(0),
        process: "one digital write".into(),
    }
}

#[test]
fn digital_oracle_compares_compiled_and_interpreted_activations() {
    let plan = crate::VerilogACompiler::new(crate::CompilerOptions::default())
        .compile_canonical_ir_module("module dut; reg q; initial q = 1'b1; endmodule", None)
        .expect("one digital write")
        .digital;
    let mut store = expected_write();
    let before = COMPARISONS.get();
    crate::canonical_ir::digital_eval::start(&plan, &plan.processes[0], &mut store)
        .expect("run the digital process");
    assert_eq!(store.next.get(), 1);
    let comparisons = COMPARISONS.get() - before;
    eprintln!("digital oracle: {comparisons} matching compiled/interpreted activations");
    assert_eq!(comparisons, 1);
}

#[test]
#[should_panic(expected = "call 0 differs")]
fn digital_oracle_rejects_an_incorrect_interpreted_write() {
    expected_write().write_signal(
        DigitalSignalId::from(0usize),
        FourStateValue::from_u64(1, 0),
    );
}

#[cfg(test)]
mod typed {
    use super::*;
    use crate::canonical_ir::digital::DigitalSensitivityTerm;
    use crate::canonical_ir::digital_eval::{DigitalWaitRequest, checkpoint::*};
    use crate::four_state::FourStateBit;

    fn fixture() -> CanonicalDigitalPlan {
        let source = "`begin_keywords \"1800-2017\"\nmodule dut;
            logic signed [3:0] raw; bit signed [7:0] q;
            always_comb q = raw;
        endmodule\n`end_keywords\n";
        crate::VerilogACompiler::default()
            .compile_canonical_ir_module(source, None)
            .unwrap()
            .digital
    }

    fn expected(plan: &CanonicalDigitalPlan, negative: bool) -> Replay {
        let mut raw = FourStateValue::from_u64(4, if negative { 9 } else { 1 });
        raw.set_bit(2, FourStateBit::Unknown);
        raw.set_bit(1, FourStateBit::HighImpedance);
        let extended = FourStateValue::from_u64(8, if negative { 0xf9 } else { 1 });
        Replay {
            journal: vec![
                Call::ReadSignal(plan.signals[0].id, Some(raw)),
                Call::WriteSignal(plan.signals[1].id, extended),
            ],
            next: Cell::new(0),
            process: "typed signed extension".into(),
        }
    }

    #[test]
    fn digital_oracle_typed_entry_warm_resume_and_retry() {
        let plan = fixture();
        let program = super::super::compile(&plan).unwrap();
        let mut kernel = DigitalKernelScratch::default();
        let comparisons = COMPARISONS.get();
        #[cfg(all(feature = "digital-oracle-a64", not(feature = "digital-oracle-wasm")))]
        let before = EMULATED.get();
        #[cfg(feature = "digital-oracle-wasm")]
        let before = WASMI.get();
        let mut checkpoint = None;
        for negative in [true, false, true] {
            let mut store = expected(&plan, negative);
            let begin = match checkpoint.as_ref() {
                None => Begin::Entry,
                Some(image) => Begin::Resume(
                    DigitalCheckpointReader::new(&plan, DigitalCheckpointLimits::default())
                        .unwrap()
                        .restore_thread_resume(image, false)
                        .unwrap(),
                ),
            };
            let outcome = run(
                &program,
                &plan,
                &plan.processes[0],
                begin,
                &mut store,
                &mut kernel,
                &mut DigitalEvalScratch::new(),
                None,
            )
            .unwrap();
            assert_eq!(store.next.get(), store.journal.len());
            let DigitalProcessOutcome::Suspended(stop) = outcome else {
                panic!("the process did not wait for raw");
            };
            let DigitalWaitRequest::Event(terms) = stop.wait() else {
                panic!("expected an event wait");
            };
            assert_eq!(
                terms.as_slice(),
                [DigitalSensitivityTerm::whole(plan.signals[0].id, None)]
            );
            checkpoint.get_or_insert_with(|| DigitalResumeCheckpoint::capture(stop.resume_state()));
        }
        assert_eq!(COMPARISONS.get() - comparisons, 3);
        #[cfg(all(feature = "digital-oracle-a64", not(feature = "digital-oracle-wasm")))]
        assert!(EMULATED.get() - before >= 3);
        #[cfg(feature = "digital-oracle-wasm")]
        assert!(WASMI.get() - before >= 3);
    }

    #[test]
    fn digital_oracle_enum_step_replays_sparse_encodings() {
        let source = "`begin_keywords \"1800-2017\"\nmodule dut;
            typedef enum logic [2:0] {A=5,B=1,C=7} t;
            t a, q;
            always_comb q = a.prev(2);
        endmodule\n`end_keywords\n";
        check_single_input(source, 3, &[(5, 1), (1, 7), (7, 5)]);
    }

    #[test]
    fn digital_oracle_shortreal_bit_conversions_preserve_payloads() {
        let source = "`begin_keywords \"1800-2017\"\nmodule dut;
            logic [31:0] a,q;
            always_comb q = $shortrealtobits($bitstoshortreal(a));
        endmodule\n`end_keywords\n";
        check_single_input(
            source,
            32,
            &[(1, 1), (0x80000000, 0x80000000), (0x7f800055, 0x7f800055)],
        );
    }

    #[test]
    fn digital_oracle_shortreal_arithmetic_and_integer_rounding() {
        let source = "`begin_keywords \"1800-2017\"\nmodule dut;
            logic [31:0] a,q;
            always_comb q = $shortrealtobits($bitstoshortreal(a)+$bitstoshortreal(32'h33800000)-1);
        endmodule\n`end_keywords\n";
        check_single_input(
            source,
            32,
            &[(0x3f800000, 0), (0x3f800001, 0x34800000), (0x3f7fffff, 0)],
        );
        let wide = "`begin_keywords \"1800-2017\"\nmodule dut;
            logic [31:0] a,q;
            always_comb q = $shortrealtobits(65'h1000001000000000+a);
        endmodule\n`end_keywords\n";
        check_single_input(wide, 32, &[(0, 0x5d800000), (1, 0x5d800001)]);
    }

    fn check_single_input(source: &str, width: u32, cases: &[(u64, u64)]) {
        let plan = crate::VerilogACompiler::default()
            .compile_canonical_ir_module(source, None)
            .unwrap()
            .digital;
        let program = super::super::compile(&plan).unwrap();
        let mut kernel = DigitalKernelScratch::default();
        let before = COMPARISONS.get();
        for &(input, expected) in cases {
            let mut store = Replay {
                journal: vec![
                    Call::ReadSignal(
                        plan.signals[0].id,
                        Some(FourStateValue::from_u64(width, input)),
                    ),
                    Call::WriteSignal(
                        plan.signals[1].id,
                        FourStateValue::from_u64(width, expected),
                    ),
                ],
                next: Cell::new(0),
                process: source.into(),
            };
            let outcome = run(
                &program,
                &plan,
                &plan.processes[0],
                Begin::Entry,
                &mut store,
                &mut kernel,
                &mut DigitalEvalScratch::new(),
                None,
            )
            .unwrap();
            assert!(matches!(outcome, DigitalProcessOutcome::Suspended(_)));
            assert_eq!(store.next.get(), store.journal.len());
        }
        assert_eq!(COMPARISONS.get() - before, cases.len());
    }

    #[test]
    #[should_panic(expected = "bad typed result: call 1 differs")]
    fn digital_oracle_detects_a_corrupted_compiled_sign_bit() {
        let plan = fixture();
        let program = super::super::compile(&plan).unwrap();
        let process = &plan.processes[0];
        compare(
            "bad typed result".into(),
            &mut expected(&plan, true),
            |recording| {
                let result = program.run_unchecked(
                    &plan,
                    process,
                    Start::Entry,
                    recording,
                    &mut DigitalKernelScratch::default(),
                    None,
                );
                // Corrupt the real compiled journal before interpreter replay.
                let mut calls = recording.journal.borrow_mut();
                let Call::WriteSignal(_, value) = &mut calls[1] else {
                    panic!("expected a typed write");
                };
                value.set_bit(7, FourStateBit::Zero);
                result
            },
            |replay| {
                start_interpreted(&plan, process, replay, &mut DigitalEvalScratch::new(), None)
            },
        )
        .unwrap();
    }
}

/// The compiled entry points' check: this program against the interpreter.
pub(crate) fn run_with<E: DigitalEnvironment + ?Sized>(
    program: &DigitalProgram,
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    begin: Begin,
    environment: &mut E,
    scratch: &mut DigitalKernelScratch,
    step_limit: Option<usize>,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    let mut interpreter = scratch.oracle.take().unwrap_or_default();
    let outcome = run(
        program,
        plan,
        process,
        begin,
        environment,
        scratch,
        &mut interpreter,
        step_limit,
    );
    scratch.oracle = Some(interpreter);
    outcome
}

/// The interpreter's entry points' check: the plan compiled, against them.
pub(crate) fn run_both<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
    begin: Begin,
    environment: &mut E,
    scratch: &mut DigitalEvalScratch,
    step_limit: Option<usize>,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    let program = super::compile(plan)
        .unwrap_or_else(|error| panic!("digital oracle: the plan does not compile: {error}"));
    let mut kernel = scratch.kernel.take().unwrap_or_default();
    let outcome = run(
        &program,
        plan,
        process,
        begin,
        environment,
        &mut kernel,
        scratch,
        step_limit,
    );
    scratch.kernel = Some(kernel);
    outcome
}
