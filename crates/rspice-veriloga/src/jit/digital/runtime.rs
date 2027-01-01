//! Running compiled digital kernels: the frame each one reads, and the
//! driver that moves a thread between them.
//!
//! A kernel runs one function from a block until something only the driver
//! can do: a call, a return, a suspension, a fork, a `disable`, a halt or an
//! error. It returns a status saying which, and a helper has left the details
//! in [`KernelContext::pending`]. The driver does that thing — enters a
//! routine, returns to a caller, packages a suspension — and runs the next
//! kernel. Calls never recurse on the machine stack, so a deeply recursive
//! automatic function costs heap, not stack.
//!
//! What the driver produces is exactly what the interpreter produces: the
//! same [`DigitalProcessOutcome`], the same [`DigitalResumeState`] (so a
//! checkpoint written by either resumes in either), the same errors, in the
//! same order.

use std::any::Any;
use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::canonical_ir::cfg::{
    CfgFunction, CfgValueKind, CfgValueType, DigitalDisableTarget, DigitalWait, is_leaf_kind,
};
use crate::canonical_ir::digital::{
    CanonicalDigitalPlan, CfgDigitalProcess, DigitalDriverId, DigitalProcessKind, DigitalRoutine,
    DigitalRoutineId, DigitalRoutineParam, DigitalScopeId, DigitalSensitivityTerm,
    DigitalSystemCallId, DigitalWriteSelect, DigitalWriteTarget,
};
use crate::canonical_ir::digital_eval::operands::{
    self, ArrayLayouts, DigitalOperands, OperandRef, WaitCapture,
};
use crate::canonical_ir::digital_eval::{
    ABORT_POLL_INTERVAL, DigitalCallerFrame, DigitalDisable, DigitalDrive, DigitalEnvironment,
    DigitalEvalError, DigitalEventProgram, DigitalFork, DigitalProcessOutcome, DigitalResumeState,
    DigitalScalar, DigitalSuspension, DigitalWaitRequest, PROGRESS_CHECK_INTERVAL, initial_slots,
    observer_step_limit, read_signal, validate_process_membership, validate_resume,
};
use crate::canonical_ir::digital_evaluator::{DigitalEvaluation, DigitalSite};
use crate::canonical_ir::digital_value::FourStateValue;
use crate::canonical_ir::ids::{
    BlockId, DigitalAnalogProbeId, DigitalProcessId, DigitalSignalId, ValueId,
};
use crate::time_scale::ModuleTimeScale;

use super::helpers::status;

/// One value's storage: `aval` and `bval` for a four-state value of at most
/// 64 bits, an integer's 32 bits zero-extended in `a`, or a real's bits in
/// `a`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Cell {
    pub(crate) a: u64,
    pub(crate) b: u64,
}

/// Where one SSA value of a compiled function lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    /// A four-state value of at most 64 bits, in its cell.
    Narrow {
        width: u32,
    },
    /// A wider four-state value, in the frame's wide storage.
    Wide {
        index: u32,
    },
    Integer,
    Real,
    /// A write's ordering token: no storage.
    Effect,
    /// A constant, read out of the function.
    Constant,
    /// A type no digital value has; reading one is refused as the
    /// interpreter refuses it.
    Other,
}

/// The storage plan of one compiled function.
#[derive(Debug, Default)]
pub(crate) struct Layout {
    /// By value id.
    pub(crate) slots: Vec<Slot>,
    /// Wide values' widths, by wide index.
    pub(crate) wide: Vec<u32>,
    /// Cells per frame: one per value, then the lowering's own.
    pub(crate) cells: u32,
    /// The entry of each analog-variable read's resume point, by
    /// `(block, instruction)`.
    pub(crate) analog_entries: HashMap<(u32, u32), u32>,
    /// The values live at each analog-variable read, by its value.
    pub(crate) analog_captures: HashMap<ValueId, Arc<[ValueId]>>,
    /// Blocks from which the thread can never suspend again.
    pub(crate) no_progress: Vec<bool>,
    /// The cell recording whether each value is defined, by value: for a
    /// value some read may find undefined, else [`NO_FLAG`]. Empty when no
    /// read can.
    pub(crate) flags: Vec<u32>,
    /// The flag cells, contiguous: emptied whenever a frame starts.
    pub(crate) first_flag: u32,
    pub(crate) flag_count: u32,
}

/// A value whose every read finds it defined.
pub(crate) const NO_FLAG: u32 = u32::MAX;

/// `kernel(context, cells, entry) -> status`.
pub(crate) type KernelFn = unsafe extern "C" fn(*mut c_void, *mut Cell, u32) -> u64;

#[derive(Clone, Copy)]
pub(crate) struct CopyLoop {
    pub(crate) source: DigitalSignalId,
    pub(crate) driver: DigitalDriverId,
    pub(crate) resume: BlockId,
}

impl CopyLoop {
    fn accepts(self, state: &DigitalResumeState) -> bool {
        state.block() == self.resume
            && state.arguments().is_empty()
            && state.slots().is_empty()
            && state.callers().is_empty()
            && state.routine().is_none()
            && state.unwinding().is_none()
            && state.analog_instruction().is_none()
    }

    // Drive at every wake, even for unchanged X/Z or a forced/delayed net.
    // Resolution, delay and observation still belong to the host.
    fn drive(
        self,
        plan: &CanonicalDigitalPlan,
        environment: &mut dyn DigitalEnvironment,
        scratch: &mut DigitalKernelScratch,
    ) -> Result<Vec<DigitalSensitivityTerm>, DigitalEvalError> {
        let src = operands::declared_signal(plan, self.source)?;
        let value = read_signal(&*environment, src)?;
        environment.drive_signal(DigitalDrive {
            driver: self.driver,
            target: DigitalWriteTarget {
                signal: self.driver.signal,
                select: DigitalWriteSelect::Whole,
            },
            value,
        });
        let mut terms = std::mem::take(&mut scratch.terms);
        terms.push(DigitalSensitivityTerm::whole(self.source, None));
        Ok(terms)
    }
}

/// One compiled function: its code, its storage plan, and the immutable
/// parameter blocks its helper calls point at.
pub(crate) struct Kernel {
    pub(crate) code: Option<KernelFn>,
    pub(crate) copy_loop: Option<CopyLoop>,
    pub(crate) layout: Layout,
    /// Never read from Rust after lowering: each is the argument of a call in
    /// the machine code, and lives here so its address stays valid.
    pub(crate) descriptors: Vec<Box<dyn Any + Send + Sync>>,
    /// The program's kernels for this function's event expressions, in the
    /// order its lowering met them.
    pub(crate) nested: Vec<usize>,
    /// Where a WebAssembly kernel reads its helpers' arguments, through the
    /// running context: the address of [`Self::descriptor_addresses`]' first.
    /// So a module holds no address, and every compile of a plan makes the
    /// same module, which the worker installs once.
    #[cfg(any(
        all(feature = "wasm-jit", target_arch = "wasm32"),
        feature = "digital-oracle-wasm"
    ))]
    pub(crate) descriptor_table: usize,
    /// Each descriptor's address, by its index.
    #[cfg(any(
        all(feature = "wasm-jit", target_arch = "wasm32"),
        feature = "digital-oracle-wasm"
    ))]
    pub(crate) descriptor_addresses: Box<[u64]>,
}

impl Kernel {
    /// Number this kernel's descriptors, for a WebAssembly kernel to find
    /// them by.
    #[cfg(any(
        all(feature = "wasm-jit", target_arch = "wasm32"),
        feature = "digital-oracle-wasm"
    ))]
    pub(crate) fn index_descriptors(&mut self) {
        let addresses: Box<[u64]> = self
            .descriptors
            .iter()
            .map(|descriptor| {
                let data = (&**descriptor as *const (dyn Any + Send + Sync)).cast::<()>();
                data as usize as u64
            })
            .collect();
        self.descriptor_table = addresses.as_ptr() as usize;
        self.descriptor_addresses = addresses;
    }
}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernel")
            .field("layout", &self.layout)
            .field("descriptors", &self.descriptors.len())
            .field("nested", &self.nested)
            .finish()
    }
}

/// Every process and routine of one plan, compiled.
pub struct DigitalProgram {
    pub(crate) identity: [u8; 32],
    /// Processes by id, then routines by id, then the functions the host
    /// evaluates, then event expressions evaluated where a function waits.
    pub(crate) kernels: Vec<Kernel>,
    pub(crate) routine_base: usize,
    /// The kernel of each function the host evaluates.
    pub(crate) evaluators: FxHashMap<DigitalSite, usize>,
    /// The executable memory the kernels' code lives in.
    pub(crate) _image: Box<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for DigitalProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DigitalProgram")
            .field("kernels", &self.kernels.len())
            .field("routine_base", &self.routine_base)
            .finish()
    }
}

/// What a helper left for the driver when it stopped the kernel.
pub(crate) enum Pending {
    None,
    Error(DigitalEvalError),
    Panic(Box<dyn Any + Send>),
    Suspend {
        wait: DigitalWaitRequest,
        resume: BlockId,
        arguments: Vec<DigitalScalar>,
    },
    Halt(DigitalSystemCallId),
    Fork {
        branches: Vec<BlockId>,
        join: BlockId,
        arguments: Vec<DigitalScalar>,
    },
    Disable {
        target: DigitalDisableTarget,
        resume: BlockId,
        arguments: Vec<DigitalScalar>,
    },
    CallFunction {
        routine: DigitalRoutineId,
        inputs: Vec<DigitalScalar>,
        copy_out: bool,
        call: ValueId,
        continuation: u32,
    },
    CallTask {
        routine: DigitalRoutineId,
        inputs: Vec<DigitalScalar>,
        ret: BlockId,
        arguments: Vec<DigitalScalar>,
    },
    Analog {
        block: BlockId,
        instruction: usize,
        probe: DigitalAnalogProbeId,
    },
}

/// Working storage a host keeps across activations, as
/// [`DigitalEvalScratch`] is for the interpreter — and like it, shared by
/// every process of the host, flag included.
///
/// [`DigitalEvalScratch`]: crate::canonical_ir::digital_eval::DigitalEvalScratch
#[derive(Default)]
pub struct DigitalKernelScratch {
    pub(crate) terms: Vec<DigitalSensitivityTerm>,
    pub(crate) resume: Vec<DigitalScalar>,
    pub(crate) event_identity: Option<[u8; 32]>,
    pub(crate) event_programs:
        HashMap<(DigitalProcessId, Option<DigitalRoutineId>, ValueId), Arc<DigitalEventProgram>>,
    pub(crate) array_layouts: ArrayLayouts,
    pub(crate) operands: Vec<FourStateValue>,
    pub(crate) edge: Vec<DigitalScalar>,
    pub(crate) call_outputs: Vec<(ValueId, Vec<DigitalScalar>)>,
    pub(crate) routine_outputs: Vec<DigitalScalar>,
    /// Whether the last task to end returned rather than being disabled.
    pub(crate) routine_completed: bool,
    /// An event expression's own working set.
    expression: Option<Box<DigitalKernelScratch>>,
    /// An event expression's result, on its way to the function that asked.
    results: Vec<DigitalScalar>,
    /// The interpreter's working set, when the oracle runs both.
    #[cfg(feature = "digital-oracle")]
    pub(crate) oracle: Option<Box<crate::canonical_ir::digital_eval::DigitalEvalScratch>>,
    /// The interpreter's working set, in a browser whose WebAssembly JIT
    /// did not qualify.
    #[cfg(all(feature = "wasm-jit", target_arch = "wasm32"))]
    interpreter: Option<Box<crate::canonical_ir::digital_eval::DigitalEvalScratch>>,
    cells: Vec<Vec<Cell>>,
    wide: Vec<Vec<FourStateValue>>,
}

impl Clone for DigitalKernelScratch {
    /// The flag a clone of a host carries; the rest is storage.
    fn clone(&self) -> Self {
        Self {
            routine_completed: self.routine_completed,
            ..Self::default()
        }
    }
}

impl std::fmt::Debug for DigitalKernelScratch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DigitalKernelScratch")
            .field("routine_completed", &self.routine_completed)
            .finish_non_exhaustive()
    }
}

impl DigitalKernelScratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take back a sensitivity list the kernel has finished with.
    pub fn recycle_terms(&mut self, mut terms: Vec<DigitalSensitivityTerm>) {
        #[cfg(all(feature = "wasm-jit", target_arch = "wasm32"))]
        if let Some(interpreter) = self.interpreter.as_mut() {
            return interpreter.recycle_terms(terms);
        }
        terms.clear();
        if terms.capacity() > self.terms.capacity() {
            self.terms = terms;
        }
    }

    fn recycle_resume(&mut self, mut arguments: Vec<DigitalScalar>) {
        arguments.clear();
        if arguments.capacity() > self.resume.capacity() {
            self.resume = arguments;
        }
    }

    /// Cells for a frame of `layout`, with no value yet defined.
    fn take_cells(&mut self, layout: &Layout) -> Vec<Cell> {
        let mut cells = self.cells.pop().unwrap_or_default();
        if cells.len() < layout.cells as usize {
            cells.resize(layout.cells as usize, Cell::default());
        }
        let flags = layout.first_flag as usize;
        cells[flags..flags + layout.flag_count as usize].fill(Cell::default());
        cells
    }

    fn take_wide(&mut self, widths: &[u32]) -> Vec<FourStateValue> {
        let mut wide = self.wide.pop().unwrap_or_default();
        wide.clear();
        wide.extend(widths.iter().map(|width| FourStateValue::zero(*width)));
        wide
    }

    fn give_back(&mut self, cells: Vec<Cell>, wide: Vec<FourStateValue>) {
        if cells.capacity() > 0 {
            self.cells.push(cells);
        }
        if wide.capacity() > 0 {
            self.wide.push(wide);
        }
    }
}

/// The running activation, as kernels and helpers see it.
///
/// `repr(C)` for its first field: kernels decrement `countdown` at offset
/// zero on every step. Everything after it is Rust's.
#[repr(C)]
pub(crate) struct KernelContext<'r> {
    /// Steps left before the next call to the poll helper.
    pub(crate) countdown: i64,
    /// The running frame's cells.
    pub(crate) cells: *mut Cell,
    pub(crate) environment: &'r mut dyn DigitalEnvironment,
    pub(crate) plan: &'r CanonicalDigitalPlan,
    pub(crate) process: &'r CfgDigitalProcess,
    pub(crate) program: &'r DigitalProgram,
    /// The running frame.
    pub(crate) function: &'r CfgFunction,
    pub(crate) kernel: &'r Kernel,
    pub(crate) routine: Option<DigitalRoutineId>,
    pub(crate) time_scale: ModuleTimeScale,
    pub(crate) wide: Vec<FourStateValue>,
    pub(crate) slots: Vec<DigitalScalar>,
    frame_cells: Vec<Cell>,
    /// The function the thread started in, which a return from every frame
    /// above it lands in.
    bottom: (&'r CfgFunction, &'r Kernel, ModuleTimeScale),
    pub(crate) depth: usize,
    /// Step accounting, as the interpreter's block loop counts.
    steps: usize,
    next_stop: usize,
    step_limit: Option<usize>,
    pub(crate) pending: Pending,
    pub(crate) unwinding: Option<DigitalScopeId>,
    pub(crate) scratch: &'r mut DigitalKernelScratch,
}

/// The program a kernel's context runs, and which of its kernels: what an
/// entry shared by every kernel needs to find the code to run.
///
/// # Safety
/// `context` is the driver's running context. The references it returns
/// outlive the kernel call; nothing borrows the context itself.
#[cfg(any(feature = "digital-oracle-a64", feature = "digital-oracle-wasm"))]
pub(crate) unsafe fn running<'r>(context: *mut c_void) -> (&'r DigitalProgram, usize) {
    // Safety: the caller's contract. Both fields are copied out before the
    // shared borrow ends.
    let (program, kernel) = unsafe {
        let context = &*(context as *const KernelContext<'r>);
        (context.program, context.kernel as *const Kernel)
    };
    // Safety: a running kernel is one of its program's.
    let index = unsafe { kernel.offset_from(program.kernels.as_ptr()) };
    (
        program,
        usize::try_from(index).expect("a kernel of the program"),
    )
}

/// One frame's values, as the operands of a shared instruction.
pub(crate) struct CellOperands<'v> {
    function: &'v CfgFunction,
    slots: &'v [Slot],
    cells: *const Cell,
    wide: &'v [FourStateValue],
}

impl DigitalOperands for CellOperands<'_> {
    fn operand(&self, id: ValueId) -> Result<OperandRef<'_>, DigitalEvalError> {
        let index = usize::from(id);
        // Safety: `cells` covers every value of `function` while the kernel
        // that lent it runs.
        let cell = || unsafe { *self.cells.add(index) };
        Ok(match self.slots[index] {
            Slot::Narrow { width } => {
                let cell = cell();
                OperandRef::FourState(Cow::Owned(FourStateValue::from_narrow_planes(
                    width, cell.a, cell.b,
                )))
            }
            Slot::Wide { index } => {
                OperandRef::FourState(Cow::Borrowed(&self.wide[index as usize]))
            }
            Slot::Integer => OperandRef::Integer(cell().a as u32 as i32),
            Slot::Real => OperandRef::Real(f64::from_bits(cell().a)),
            Slot::Effect => OperandRef::Effect,
            Slot::Constant | Slot::Other => match &self.function.value(id).kind {
                CfgValueKind::FourStateConstant(value) => {
                    OperandRef::FourState(Cow::Borrowed(value))
                }
                CfgValueKind::IntegerConstant(value) => OperandRef::Integer(*value),
                CfgValueKind::RealConstant(value) => OperandRef::Real(*value),
                kind if is_leaf_kind(kind) => {
                    return Err(DigitalEvalError::AnalogValueInProcess(id));
                }
                _ => return Err(DigitalEvalError::UndefinedValue(id)),
            },
        })
    }
}

impl<'r> KernelContext<'r> {
    /// The running frame's operands.
    pub(crate) fn ops(&self) -> CellOperands<'_> {
        CellOperands {
            function: self.function,
            slots: &self.kernel.layout.slots,
            cells: self.cells,
            wide: &self.wide,
        }
    }

    /// The running frame's operands, the environment, and the scratch, apart.
    pub(crate) fn split(
        &mut self,
    ) -> (
        CellOperands<'_>,
        &mut dyn DigitalEnvironment,
        &mut DigitalKernelScratch,
    ) {
        (
            CellOperands {
                function: self.function,
                slots: &self.kernel.layout.slots,
                cells: self.cells,
                wide: &self.wide,
            },
            &mut *self.environment,
            &mut *self.scratch,
        )
    }

    /// Frames below the running one.
    pub(crate) fn depth(&self) -> usize {
        self.depth
    }

    /// Store an instruction's result where its value lives.
    pub(crate) fn define(
        &mut self,
        id: ValueId,
        value: DigitalScalar,
    ) -> Result<(), DigitalEvalError> {
        let index = usize::from(id);
        // Safety: as in `CellOperands::operand`.
        let cell = unsafe { &mut *self.cells.add(index) };
        match (self.kernel.layout.slots[index], value) {
            (Slot::Narrow { width }, DigitalScalar::FourState(value)) if value.width() == width => {
                let (a, b) = value
                    .narrow_planes()
                    .expect("a value of at most 64 bits is inline");
                *cell = Cell { a, b };
            }
            (Slot::Wide { index }, DigitalScalar::FourState(value))
                if value.width() == self.kernel.layout.wide[index as usize] =>
            {
                self.wide[index as usize] = value;
            }
            (Slot::Integer, DigitalScalar::Integer(value)) => {
                *cell = Cell {
                    a: u64::from(value as u32),
                    b: 0,
                };
            }
            (Slot::Real, DigitalScalar::Real(value)) => {
                *cell = Cell {
                    a: value.to_bits(),
                    b: 0,
                };
            }
            (Slot::Effect, DigitalScalar::Effect) | (Slot::Constant, _) => {}
            _ => return Err(DigitalEvalError::ValueTypeMismatch(id)),
        }
        Ok(())
    }

    /// Leave a helper's answer for the kernel to load.
    pub(crate) fn set_cell(&mut self, cell: u32, value: u64) {
        // Safety: the lowering reserved `cell` in this frame.
        unsafe { (*self.cells.add(cell as usize)).a = value };
    }

    pub(crate) fn fail(&mut self, error: DigitalEvalError) -> u64 {
        self.pending = Pending::Error(error);
        status::ERROR
    }

    /// One step taken: the interpreter's per-step checks, at the steps it
    /// makes them.
    pub(crate) fn poll(&mut self, block: u64) -> u64 {
        let step = self.next_stop;
        if let Some(limit) = self.step_limit
            && step > limit
        {
            return self.fail(DigitalEvalError::StepLimitExceeded(limit));
        }
        self.steps = step;
        if step % ABORT_POLL_INTERVAL == 0 {
            let aborted = rspice_veriloga_runtime::loop_abort::aborted();
            #[cfg(feature = "digital-oracle")]
            super::oracle::note_abort(aborted);
            if aborted {
                return self.fail(DigitalEvalError::Aborted);
            }
        }
        if step % PROGRESS_CHECK_INTERVAL == 0 && self.kernel.layout.no_progress[block as usize] {
            return self.fail(DigitalEvalError::LoopNeverWaits);
        }
        self.arm_countdown();
        status::CONTINUE
    }

    fn arm_countdown(&mut self) {
        let step = self.steps;
        let next_multiple = |interval: usize| (step / interval + 1) * interval;
        let mut stop =
            next_multiple(ABORT_POLL_INTERVAL).min(next_multiple(PROGRESS_CHECK_INTERVAL));
        if let Some(limit) = self.step_limit {
            stop = stop.min(limit.saturating_add(1));
        }
        self.next_stop = stop;
        self.countdown = (stop - step) as i64;
    }

    /// Evaluate a wait's operands into the request the kernel subscribes
    /// with, as the interpreter does.
    pub(crate) fn capture_wait(
        &mut self,
        wait: &DigitalWait,
    ) -> Result<Option<DigitalWaitRequest>, DigitalEvalError> {
        let ops = CellOperands {
            function: self.function,
            slots: &self.kernel.layout.slots,
            cells: self.cells,
            wide: &self.wide,
        };
        let scratch = &mut *self.scratch;
        let mut capture = WaitCapture {
            plan: self.plan,
            process: self.process.id,
            routine: self.routine,
            function: self.function,
            terms: &mut scratch.terms,
            event_programs: &mut scratch.event_programs,
        };
        operands::capture_wait(&mut capture, &ops, wait, &*self.environment)
    }

    pub(crate) fn take_resume_buffer(&mut self) -> Vec<DigitalScalar> {
        let mut arguments = std::mem::take(&mut self.scratch.resume);
        arguments.clear();
        arguments
    }

    pub(crate) fn recycle_resume(&mut self, arguments: Vec<DigitalScalar>) {
        self.scratch.recycle_resume(arguments);
    }

    /// Cross an edge whose values do not all fit a cell: read every argument,
    /// then bind every parameter.
    pub(crate) fn cross(
        &mut self,
        target: BlockId,
        args: &[ValueId],
    ) -> Result<(), DigitalEvalError> {
        let mut edge = std::mem::take(&mut self.scratch.edge);
        edge.clear();
        {
            let ops = self.ops();
            for arg in args {
                match ops.operand(*arg) {
                    Ok(value) => edge.push(value.into_owned()),
                    Err(error) => {
                        edge.clear();
                        self.scratch.edge = edge;
                        return Err(error);
                    }
                }
            }
        }
        let result = self.bind_from(target, &mut edge);
        self.scratch.edge = edge;
        result
    }

    /// Bind `values` to `block`'s parameters, refusing a count that differs.
    fn bind_from(
        &mut self,
        block: BlockId,
        values: &mut Vec<DigitalScalar>,
    ) -> Result<(), DigitalEvalError> {
        let params = &self.function.block(block).params;
        if params.len() != values.len() {
            let found = values.len();
            values.clear();
            return Err(DigitalEvalError::ArgumentArityMismatch {
                target: block,
                expected: params.len(),
                found,
            });
        }
        for (param, value) in params.iter().zip(values.drain(..)) {
            self.define(*param, value)?;
        }
        Ok(())
    }

    /// An event expression's value: its function run to its end on a working
    /// set of its own, with the same block limit as the interpreter.
    pub(crate) fn run_expression(
        &mut self,
        id: ValueId,
        nested: usize,
        result: ValueId,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        let CfgValueKind::DigitalExpression { function, .. } = &self.function.value(id).kind else {
            unreachable!("an expression node")
        };
        let function: &'r CfgFunction = function;
        let kernel = &self.program.kernels[self.kernel.nested[nested]];
        let mut storage = self.scratch.expression.take().unwrap_or_default();
        let mut values = std::mem::take(&mut self.scratch.results);
        let outcome = run_thread(
            self.program,
            self.plan,
            self.process,
            (function, kernel, self.time_scale),
            Start::Expression,
            &mut *self.environment,
            &mut storage,
            observer_step_limit(self.plan, function),
            Some(Expression {
                results: &[result],
                slots: &mut self.slots,
                values: &mut values,
            }),
        );
        let value = values.pop();
        self.scratch.results = values;
        self.scratch.expression = Some(storage);
        match outcome? {
            DigitalProcessOutcome::Finished => {
                value.ok_or(DigitalEvalError::UndefinedValue(result))
            }
            _ => Err(DigitalEvalError::InvalidEventExpression {
                value: id,
                detail: "an event expression must not suspend or halt".into(),
            }),
        }
    }

    /// The function and kernel of a frame running `routine`.
    fn frame_of(
        &self,
        routine: Option<DigitalRoutineId>,
    ) -> Result<(&'r CfgFunction, &'r Kernel, ModuleTimeScale), DigitalEvalError> {
        Ok(match routine {
            Some(id) => {
                let declared = routine_of(self.plan, id)?;
                (
                    &declared.function,
                    &self.program.kernels[self.program.routine_base + id.index()],
                    declared.time_scale,
                )
            }
            None => self.bottom,
        })
    }

    /// Make a fresh frame for `routine` the running one, returning the one
    /// it displaced.
    fn switch_to(
        &mut self,
        routine: Option<DigitalRoutineId>,
        slots: Vec<DigitalScalar>,
    ) -> Result<Frame<'r>, DigitalEvalError> {
        let (function, kernel, time_scale) = self.frame_of(routine)?;
        let cells = self.scratch.take_cells(&kernel.layout);
        let wide = self.scratch.take_wide(&kernel.layout.wide);
        let mut frame = Frame {
            routine,
            function,
            kernel,
            time_scale,
            cells,
            wide,
            slots,
        };
        self.swap_frame(&mut frame);
        Ok(frame)
    }

    /// Exchange the running frame with `frame`.
    fn swap_frame(&mut self, frame: &mut Frame<'r>) {
        std::mem::swap(&mut self.routine, &mut frame.routine);
        std::mem::swap(&mut self.function, &mut frame.function);
        std::mem::swap(&mut self.kernel, &mut frame.kernel);
        std::mem::swap(&mut self.time_scale, &mut frame.time_scale);
        std::mem::swap(&mut self.frame_cells, &mut frame.cells);
        std::mem::swap(&mut self.wide, &mut frame.wide);
        std::mem::swap(&mut self.slots, &mut frame.slots);
        self.cells = self.frame_cells.as_mut_ptr();
    }

    /// Give a frame's storage back, keeping its slots.
    fn release(&mut self, frame: Frame<'r>) -> Vec<DigitalScalar> {
        self.scratch.give_back(frame.cells, frame.wide);
        frame.slots
    }

    /// Enter `routine` with `inputs` copied into its storage (IEEE 1364-2005
    /// section 10.2.2): the displaced frame and the entry to run.
    fn enter_routine(
        &mut self,
        id: DigitalRoutineId,
        inputs: Vec<DigitalScalar>,
    ) -> Result<(Frame<'r>, u32), DigitalEvalError> {
        let routine = routine_of(self.plan, id)?;
        let slots = initial_slots(routine);
        let caller = self.switch_to(Some(id), slots)?;
        let mut inputs = inputs.into_iter();
        for param in routine.inputs() {
            let value = inputs.next().ok_or(DigitalEvalError::InvalidRoutineCall {
                routine: id,
                detail: "too few arguments",
            })?;
            operands::store_routine_param(
                self.plan,
                &mut *self.environment,
                &mut self.slots,
                id,
                param,
                value,
            )?;
        }
        if inputs.next().is_some() {
            return Err(DigitalEvalError::InvalidRoutineCall {
                routine: id,
                detail: "too many arguments",
            });
        }
        Ok((caller, usize::from(routine.function.entry) as u32))
    }

    fn load(
        &self,
        id: DigitalRoutineId,
        param: &DigitalRoutineParam,
    ) -> Result<DigitalScalar, DigitalEvalError> {
        operands::load_routine_param(self.plan, &*self.environment, &self.slots, id, param)
    }
}

pub(crate) fn routine_of(
    plan: &CanonicalDigitalPlan,
    routine: DigitalRoutineId,
) -> Result<&DigitalRoutine, DigitalEvalError> {
    plan.routine(routine)
        .ok_or(DigitalEvalError::InvalidRoutineCall {
            routine,
            detail: "the plan does not declare it",
        })
}

/// A frame that is not running.
struct Frame<'r> {
    routine: Option<DigitalRoutineId>,
    function: &'r CfgFunction,
    kernel: &'r Kernel,
    time_scale: ModuleTimeScale,
    cells: Vec<Cell>,
    wide: Vec<FourStateValue>,
    slots: Vec<DigitalScalar>,
}

/// A frame below the running one.
enum Saved<'r> {
    /// A task enable, waiting for the task to end. Its values for the resume
    /// block were evaluated at the enable; its cells are gone, as the
    /// interpreter's value table is.
    Task {
        routine: Option<DigitalRoutineId>,
        ret: BlockId,
        arguments: Vec<DigitalScalar>,
        slots: Vec<DigitalScalar>,
    },
    /// A function call in the middle of a block, with the caller's values.
    Function {
        frame: Frame<'r>,
        call: ValueId,
        copy_out: bool,
        continuation: u32,
        call_outputs: usize,
    },
}

/// Where a thread starts.
pub(crate) enum Start {
    /// A process's entry block.
    Entry,
    /// A stored state.
    Resume(DigitalResumeState),
    /// An event expression's entry block, bound like any block's.
    Expression,
}

impl DigitalProgram {
    /// Run `process` from its entry until it suspends or ends, entering at
    /// most `step_limit` blocks when one is given.
    pub fn start<E: DigitalEnvironment>(
        &self,
        plan: &CanonicalDigitalPlan,
        process: &CfgDigitalProcess,
        environment: &mut E,
        scratch: &mut DigitalKernelScratch,
        step_limit: Option<usize>,
    ) -> Result<DigitalProcessOutcome, DigitalEvalError> {
        #[cfg(all(feature = "wasm-jit", target_arch = "wasm32"))]
        if self.interpreted() {
            let interpreter = scratch.interpreter.get_or_insert_default();
            return crate::canonical_ir::digital_eval::start_interpreted(
                plan,
                process,
                environment,
                interpreter,
                step_limit,
            );
        }
        #[cfg(feature = "digital-oracle")]
        {
            super::oracle::run_with(
                self,
                plan,
                process,
                super::oracle::Begin::Entry,
                environment,
                scratch,
                step_limit,
            )
        }
        #[cfg(not(feature = "digital-oracle"))]
        self.run_unchecked(
            plan,
            process,
            Start::Entry,
            environment,
            scratch,
            step_limit,
        )
    }

    /// Resume `process` from a state either executor produced.
    pub fn resume<E: DigitalEnvironment>(
        &self,
        plan: &CanonicalDigitalPlan,
        process: &CfgDigitalProcess,
        state: DigitalResumeState,
        environment: &mut E,
        scratch: &mut DigitalKernelScratch,
        step_limit: Option<usize>,
    ) -> Result<DigitalProcessOutcome, DigitalEvalError> {
        #[cfg(all(feature = "wasm-jit", target_arch = "wasm32"))]
        if self.interpreted() {
            let interpreter = scratch.interpreter.get_or_insert_default();
            return crate::canonical_ir::digital_eval::resume_interpreted(
                plan,
                process,
                state,
                environment,
                interpreter,
                step_limit,
            );
        }
        #[cfg(feature = "digital-oracle")]
        {
            super::oracle::run_with(
                self,
                plan,
                process,
                super::oracle::Begin::Resume(state),
                environment,
                scratch,
                step_limit,
            )
        }
        #[cfg(not(feature = "digital-oracle"))]
        self.run_unchecked(
            plan,
            process,
            Start::Resume(state),
            environment,
            scratch,
            step_limit,
        )
    }

    /// An unbounded host activation can borrow a copy loop's empty resume
    /// frame. On success it keeps that frame and waits on the returned terms.
    /// None leaves everything untouched for the ordinary resume path.
    #[doc(hidden)]
    pub fn try_resume_copy(
        &self,
        plan: &CanonicalDigitalPlan,
        process: &CfgDigitalProcess,
        state: &DigitalResumeState,
        environment: &mut dyn DigitalEnvironment,
        scratch: &mut DigitalKernelScratch,
    ) -> Result<Option<Vec<DigitalSensitivityTerm>>, DigitalEvalError> {
        if cfg!(feature = "digital-oracle") || process.kind != DigitalProcessKind::ContinuousAssign
        {
            return Ok(None);
        }
        #[cfg(all(feature = "wasm-jit", target_arch = "wasm32"))]
        if self.interpreted() {
            return Ok(None);
        }
        let Some(copy) = self
            .kernels
            .get(usize::from(process.id))
            .and_then(|k| k.copy_loop)
        else {
            return Ok(None);
        };
        if !copy.accepts(state) {
            return Ok(None);
        }
        validate_resume(plan, process, state)?;
        if plan.content_identity != self.identity {
            return Err(DigitalEvalError::ResumePlanMismatch);
        }
        copy.drive(plan, environment, scratch).map(Some)
    }

    /// Whether this program keeps the interpreter: a browser whose
    /// WebAssembly JIT did not qualify installs no module.
    #[cfg(all(feature = "wasm-jit", target_arch = "wasm32"))]
    pub(crate) fn interpreted(&self) -> bool {
        self._image.is::<super::wasm::Interpreted>()
    }

    /// Run `evaluation`'s kernel to its end, its frame's automatic variables
    /// lent in `slots`, and leave its results in `values`. `false` when it
    /// stopped anywhere but at its end.
    // A host build with the browser's JIT alone compiles kernels it never runs.
    #[cfg_attr(not(digital_kernels), allow(dead_code))]
    pub(crate) fn evaluate(
        &self,
        evaluation: &DigitalEvaluation<'_>,
        environment: &mut dyn DigitalEnvironment,
        slots: &mut Vec<DigitalScalar>,
        scratch: &mut DigitalKernelScratch,
        values: &mut Vec<DigitalScalar>,
    ) -> Result<bool, DigitalEvalError> {
        #[cfg(feature = "digital-oracle")]
        {
            super::oracle::evaluate(self, evaluation, environment, slots, scratch, values)
        }
        #[cfg(not(feature = "digital-oracle"))]
        self.evaluate_unchecked(evaluation, environment, slots, scratch, values)
    }

    /// [`Self::evaluate`] on the compiled path alone.
    pub(crate) fn evaluate_unchecked(
        &self,
        evaluation: &DigitalEvaluation<'_>,
        environment: &mut dyn DigitalEnvironment,
        slots: &mut Vec<DigitalScalar>,
        scratch: &mut DigitalKernelScratch,
        values: &mut Vec<DigitalScalar>,
    ) -> Result<bool, DigitalEvalError> {
        if evaluation.plan.content_identity != self.identity {
            return Err(DigitalEvalError::ResumePlanMismatch);
        }
        let kernel = match evaluation.site {
            DigitalSite::Process(index) => index,
            site => *self
                .evaluators
                .get(&site)
                .ok_or(DigitalEvalError::ResumePlanMismatch)?,
        };
        let outcome = run_thread(
            self,
            evaluation.plan,
            evaluation.process,
            (
                evaluation.function,
                &self.kernels[kernel],
                evaluation.time_scale,
            ),
            Start::Expression,
            environment,
            scratch,
            evaluation.step_limit,
            Some(Expression {
                results: evaluation.results,
                slots,
                values,
            }),
        )?;
        Ok(matches!(outcome, DigitalProcessOutcome::Finished))
    }

    /// Run one activation on the compiled path alone.
    pub(crate) fn run_unchecked(
        &self,
        plan: &CanonicalDigitalPlan,
        process: &CfgDigitalProcess,
        start: Start,
        environment: &mut dyn DigitalEnvironment,
        scratch: &mut DigitalKernelScratch,
        step_limit: Option<usize>,
    ) -> Result<DigitalProcessOutcome, DigitalEvalError> {
        match &start {
            Start::Entry => validate_process_membership(plan, process)?,
            Start::Resume(state) => validate_resume(plan, process, state)?,
            Start::Expression => {}
        }
        if plan.content_identity != self.identity {
            return Err(DigitalEvalError::ResumePlanMismatch);
        }
        let kernel = &self.kernels[usize::from(process.id)];
        // The same empty frame resumes after each drive. Keep this an
        // ordinary activation: a drive at every wake, even for unchanged X/Z
        // or a forced/delayed net, followed by a wait on the source.
        if let Some(copy) = kernel.copy_loop
            && process.kind == DigitalProcessKind::ContinuousAssign
            && step_limit.is_none()
            && let Start::Resume(ref state) = start
            && copy.accepts(state)
        {
            let terms = copy.drive(plan, environment, scratch)?;
            let Start::Resume(state) = start else {
                unreachable!()
            };
            return Ok(DigitalProcessOutcome::Suspended(DigitalSuspension::new(
                DigitalWaitRequest::Event(terms),
                state,
            )));
        }
        run_thread(
            self,
            plan,
            process,
            (&process.function, kernel, process.time_scale),
            start,
            environment,
            scratch,
            step_limit,
            None,
        )
    }
}

/// What a thread run for its values takes and leaves.
struct Expression<'e> {
    /// The values of its function to read.
    results: &'e [ValueId],
    /// The automatic variables of the frame it reads, lent for the run.
    slots: &'e mut Vec<DigitalScalar>,
    /// Where the results go, in order, when it runs to its end.
    values: &'e mut Vec<DigitalScalar>,
}

/// Run one thread to its suspension or end, and read an `expression`'s
/// results out of its bottom frame when it finishes there.
#[allow(clippy::too_many_arguments)]
fn run_thread<'r>(
    program: &'r DigitalProgram,
    plan: &'r CanonicalDigitalPlan,
    process: &'r CfgDigitalProcess,
    bottom: (&'r CfgFunction, &'r Kernel, ModuleTimeScale),
    start: Start,
    environment: &'r mut dyn DigitalEnvironment,
    scratch: &'r mut DigitalKernelScratch,
    step_limit: Option<usize>,
    mut expression: Option<Expression<'_>>,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    if scratch.event_identity != Some(plan.content_identity) {
        scratch.event_programs.clear();
        scratch.array_layouts.clear();
        scratch.event_identity = Some(plan.content_identity);
    }
    scratch.call_outputs.clear();
    let frame_cells = scratch.take_cells(&bottom.1.layout);
    let wide = scratch.take_wide(&bottom.1.layout.wide);
    let mut context = KernelContext {
        countdown: 0,
        cells: std::ptr::null_mut(),
        environment,
        plan,
        process,
        program,
        function: bottom.0,
        kernel: bottom.1,
        routine: None,
        time_scale: bottom.2,
        wide,
        // Read the running activation's automatic variables while the
        // outer kernel is suspended for a pure event expression.
        slots: expression
            .as_mut()
            .map(|expression| std::mem::take(expression.slots))
            .unwrap_or_default(),
        frame_cells,
        bottom,
        depth: 0,
        steps: 0,
        next_stop: 0,
        step_limit,
        pending: Pending::None,
        unwinding: None,
        scratch,
    };
    context.cells = context.frame_cells.as_mut_ptr();
    context.arm_countdown();
    let mut frames = Vec::new();
    let mut outcome = prepare(&mut context, &mut frames, start)
        .and_then(|entry| drive(&mut context, &mut frames, entry));
    if let Some(expression) = expression
        && matches!(outcome, Ok(DigitalProcessOutcome::Finished))
    {
        *expression.slots = std::mem::take(&mut context.slots);
        for &result in expression.results {
            match context.ops().operand(result) {
                Ok(value) => expression.values.push(value.into_owned()),
                Err(error) => {
                    outcome = Err(error);
                    break;
                }
            }
        }
    }
    // Frames a refusal left behind give their storage back too.
    for frame in frames {
        if let Saved::Function { frame, .. } = frame {
            context.release(frame);
        }
    }
    let KernelContext {
        frame_cells,
        wide,
        scratch,
        ..
    } = context;
    scratch.give_back(frame_cells, wide);
    outcome
}

/// Make the start state's frames and bind its values; the entry to run.
fn prepare<'r>(
    context: &mut KernelContext<'r>,
    frames: &mut Vec<Saved<'r>>,
    start: Start,
) -> Result<u32, DigitalEvalError> {
    let state = match start {
        Start::Entry => {
            let entry = context.function.entry;
            if !context.function.block(entry).params.is_empty() {
                return Err(DigitalEvalError::EntryBlockHasParameters(entry));
            }
            return Ok(usize::from(entry) as u32);
        }
        Start::Expression => {
            let entry = context.function.entry;
            let mut none = Vec::new();
            context.bind_from(entry, &mut none)?;
            return Ok(usize::from(entry) as u32);
        }
        Start::Resume(state) => state,
    };
    let block = state.block();
    let analog = state.analog_instruction();
    let routine = state.routine();
    // Only a task's return completes it. A thread resumed straight into an
    // enable's resume block left a disabled task, which copies nothing back.
    context.scratch.routine_completed = false;
    context.unwinding = state.unwinding();
    let (mut arguments, slots, callers) = state.into_frames();
    if routine.is_some() || !callers.is_empty() {
        let displaced = context.switch_to(routine, slots)?;
        context.release(displaced);
        for caller in callers {
            let (function, _, _) = context.frame_of(caller.routine)?;
            if usize::from(caller.ret) >= function.blocks.len() {
                return Err(DigitalEvalError::ResumeBlockOutOfRange {
                    block: caller.ret,
                    blocks: function.blocks.len(),
                });
            }
            frames.push(Saved::Task {
                routine: caller.routine,
                ret: caller.ret,
                arguments: caller.arguments,
                slots: caller.slots,
            });
        }
        context.depth = frames.len();
    }
    let entry = match analog {
        Some(instruction) => {
            let entry = context
                .kernel
                .layout
                .analog_entries
                .get(&(usize::from(block) as u32, instruction as u32))
                .copied()
                .ok_or(DigitalEvalError::InvalidAnalogResume { block, instruction })?;
            let value = context.function.block(block).instructions[instruction].result;
            let captures = Arc::clone(&context.kernel.layout.analog_captures[&value]);
            if captures.len() != arguments.len() {
                return Err(DigitalEvalError::ArgumentArityMismatch {
                    target: block,
                    expected: captures.len(),
                    found: arguments.len(),
                });
            }
            for (id, value) in captures.iter().zip(arguments.drain(..)) {
                context.define(*id, value)?;
                if let Some(&cell) = context.kernel.layout.flags.get(usize::from(*id))
                    && cell != NO_FLAG
                {
                    context.set_cell(cell, 1);
                }
            }
            entry
        }
        None => {
            context.bind_from(block, &mut arguments)?;
            usize::from(block) as u32
        }
    };
    context.scratch.recycle_resume(arguments);
    Ok(entry)
}

/// Run kernels until the thread suspends or ends.
fn drive<'r>(
    context: &mut KernelContext<'r>,
    frames: &mut Vec<Saved<'r>>,
    mut entry: u32,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    loop {
        let code = context.kernel.code.expect("a published kernel");
        // Safety: the kernel was compiled from the running function and reads
        // only its own cells and the context's leading counter.
        let status = unsafe {
            code(
                context as *mut KernelContext<'r> as *mut c_void,
                context.cells,
                entry,
            )
        };
        // A module the worker evicted answers before running anything: it
        // is installed again, in the same slots, and the call made once more.
        #[cfg(all(
            feature = "wasm-jit",
            target_arch = "wasm32",
            not(any(feature = "digital-oracle-a64", feature = "digital-oracle-wasm"))
        ))]
        let status = if status == super::wasm::UNKNOWN_KERNEL {
            super::wasm::reinstall(context.program);
            // Safety: as above.
            let status = unsafe {
                code(
                    context as *mut KernelContext<'r> as *mut c_void,
                    context.cells,
                    entry,
                )
            };
            if status == super::wasm::UNKNOWN_KERNEL {
                super::wasm::still_missing(context.program);
            }
            status
        } else {
            status
        };
        let pending = std::mem::replace(&mut context.pending, Pending::None);
        match (status, pending) {
            (status::RETURN, _) => match return_from_routine(context, frames)? {
                Some(next) => entry = next,
                None => return Ok(DigitalProcessOutcome::Finished),
            },
            (status::ERROR, Pending::Error(error)) => return Err(error),
            (status::PANIC, Pending::Panic(payload)) => std::panic::resume_unwind(payload),
            (status::HALT, Pending::Halt(site)) => return Ok(DigitalProcessOutcome::Halted(site)),
            (
                status::SUSPEND,
                Pending::Suspend {
                    wait,
                    resume,
                    arguments,
                },
            ) => {
                let callers = suspended_callers(context, frames)?;
                let state = DigitalResumeState::from_parts(
                    context.plan.content_identity,
                    context.process.id,
                    resume,
                    None,
                    arguments,
                    context.routine,
                    std::mem::take(&mut context.slots),
                    callers,
                    None,
                );
                return Ok(DigitalProcessOutcome::Suspended(DigitalSuspension::new(
                    wait, state,
                )));
            }
            (
                status::FORK,
                Pending::Fork {
                    branches,
                    join,
                    arguments,
                },
            ) => {
                let branches = branches
                    .iter()
                    .map(|branch| {
                        DigitalResumeState::from_parts(
                            context.plan.content_identity,
                            context.process.id,
                            *branch,
                            None,
                            Vec::new(),
                            context.routine,
                            context.slots.clone(),
                            Vec::new(),
                            None,
                        )
                    })
                    .collect();
                let join = leave_at(context, frames, join, arguments)?;
                return Ok(DigitalProcessOutcome::Forked(DigitalFork::new(
                    branches, join,
                )));
            }
            (
                status::DISABLE,
                Pending::Disable {
                    target,
                    resume,
                    arguments,
                },
            ) => {
                let resume = leave_at(context, frames, resume, arguments)?;
                return Ok(DigitalProcessOutcome::Disabling(DigitalDisable::new(
                    target, resume,
                )));
            }
            (
                status::CALL_FUNCTION,
                Pending::CallFunction {
                    routine,
                    inputs,
                    copy_out,
                    call,
                    continuation,
                },
            ) => {
                let call_outputs = context.scratch.call_outputs.len();
                let (frame, callee) = context.enter_routine(routine, inputs)?;
                frames.push(Saved::Function {
                    frame,
                    call,
                    copy_out,
                    continuation,
                    call_outputs,
                });
                context.depth = frames.len();
                entry = callee;
            }
            (
                status::CALL_TASK,
                Pending::CallTask {
                    routine,
                    inputs,
                    ret,
                    arguments,
                },
            ) => {
                let caller = context.routine;
                let (frame, callee) = context.enter_routine(routine, inputs)?;
                let slots = context.release(frame);
                frames.push(Saved::Task {
                    routine: caller,
                    ret,
                    arguments,
                    slots,
                });
                context.depth = frames.len();
                entry = callee;
            }
            (
                status::ANALOG,
                Pending::Analog {
                    block,
                    instruction,
                    probe,
                },
            ) => return suspend_analog_read(context, block, instruction, probe),
            (status, _) => unreachable!("kernel status {status} without its details"),
        }
    }
}

/// End the running routine's activation and return to its caller; `None`
/// when the running frame is the bottom one.
fn return_from_routine<'r>(
    context: &mut KernelContext<'r>,
    frames: &mut Vec<Saved<'r>>,
) -> Result<Option<u32>, DigitalEvalError> {
    let Some(saved) = frames.pop() else {
        return Ok(None);
    };
    context.depth = frames.len();
    let Some(id) = context.routine else {
        return Err(DigitalEvalError::InvalidRoutineCall {
            routine: DigitalRoutineId(u32::MAX),
            detail: "a frame returned to a caller without a routine",
        });
    };
    let routine = routine_of(context.plan, id)?;
    match saved {
        Saved::Function {
            mut frame,
            call,
            copy_out,
            continuation,
            call_outputs,
        } => {
            let value = match &routine.result {
                Some(result) => context.load(id, result)?,
                None if routine.kind
                    == crate::canonical_ir::digital::DigitalRoutineKind::VoidFunction =>
                {
                    DigitalScalar::Effect
                }
                None => {
                    return Err(DigitalEvalError::InvalidRoutineCall {
                        routine: id,
                        detail: "a task was called as a function",
                    });
                }
            };
            if copy_out {
                let mut outputs = std::mem::take(&mut context.scratch.routine_outputs);
                outputs.clear();
                for param in routine.outputs() {
                    outputs.push(context.load(id, param)?);
                }
                context.scratch.routine_outputs = outputs;
            }
            context.swap_frame(&mut frame);
            context.release(frame);
            context.scratch.call_outputs.truncate(call_outputs);
            context.define(call, value)?;
            Ok(Some(continuation))
        }
        Saved::Task {
            routine: caller,
            ret,
            mut arguments,
            slots,
        } => {
            let mut outputs = std::mem::take(&mut context.scratch.routine_outputs);
            outputs.clear();
            for param in routine.outputs() {
                outputs.push(context.load(id, param)?);
            }
            context.scratch.routine_outputs = outputs;
            context.scratch.routine_completed = true;
            let callee = context.switch_to(caller, slots)?;
            context.release(callee);
            context.scratch.call_outputs.clear();
            context.bind_from(ret, &mut arguments)?;
            Ok(Some(usize::from(ret) as u32))
        }
    }
}

/// The task-enable frames below a suspension, outermost first. A function
/// never suspends, so a function frame here is a malformed plan.
fn suspended_callers<'r>(
    context: &mut KernelContext<'r>,
    frames: &mut Vec<Saved<'r>>,
) -> Result<Vec<DigitalCallerFrame>, DigitalEvalError> {
    let mut callers = Vec::with_capacity(frames.len());
    let mut refusal = None;
    for frame in std::mem::take(frames) {
        match frame {
            Saved::Task {
                routine,
                ret,
                arguments,
                slots,
            } => callers.push(DigitalCallerFrame {
                routine,
                ret,
                arguments,
                slots,
            }),
            Saved::Function { frame, .. } => {
                if refusal.is_none() {
                    refusal = Some(DigitalEvalError::InvalidRoutineCall {
                        routine: frame.routine.unwrap_or(DigitalRoutineId(u32::MAX)),
                        detail: "a function suspended",
                    });
                }
                context.release(frame);
            }
        }
    }
    context.depth = 0;
    match refusal {
        Some(error) => Err(error),
        None => Ok(callers),
    }
}

/// Hand the running thread to the kernel, to go on at `block` with these
/// values and every frame it has.
fn leave_at<'r>(
    context: &mut KernelContext<'r>,
    frames: &mut Vec<Saved<'r>>,
    block: BlockId,
    arguments: Vec<DigitalScalar>,
) -> Result<DigitalResumeState, DigitalEvalError> {
    let params = context.function.block(block).params.len();
    if arguments.len() != params {
        return Err(DigitalEvalError::ArgumentArityMismatch {
            target: block,
            expected: params,
            found: arguments.len(),
        });
    }
    let slots = std::mem::take(&mut context.slots);
    Ok(DigitalResumeState::from_parts(
        context.plan.content_identity,
        context.process.id,
        block,
        None,
        arguments,
        context.routine,
        slots,
        suspended_callers(context, frames)?,
        None,
    ))
}

fn suspend_analog_read(
    context: &mut KernelContext<'_>,
    block: BlockId,
    instruction: usize,
    probe: DigitalAnalogProbeId,
) -> Result<DigitalProcessOutcome, DigitalEvalError> {
    if let Some(routine) = context.routine {
        // A continuous-domain read inside a routine would have to resume in
        // the middle of the routine's frame; refused rather than resumed in
        // the wrong function.
        return Err(DigitalEvalError::InvalidRoutineCall {
            routine,
            detail: "an analog-owned variable read cannot suspend inside a task or function",
        });
    }
    let value = context.function.block(block).instructions[instruction].result;
    let captures = Arc::clone(&context.kernel.layout.analog_captures[&value]);
    let mut arguments = context.take_resume_buffer();
    {
        let ops = context.ops();
        for id in captures.iter() {
            match ops.operand(*id) {
                Ok(value) => arguments.push(value.into_owned()),
                Err(error) => {
                    context.recycle_resume(arguments);
                    return Err(error);
                }
            }
        }
    }
    Ok(DigitalProcessOutcome::Suspended(DigitalSuspension::new(
        DigitalWaitRequest::AnalogSample(probe),
        DigitalResumeState::from_parts(
            context.plan.content_identity,
            context.process.id,
            block,
            Some(instruction),
            arguments,
            None,
            Vec::new(),
            Vec::new(),
            None,
        ),
    )))
}

/// The storage of a value of type `ty`.
pub(crate) fn slot_for(ty: CfgValueType, wide: &mut Vec<u32>) -> Slot {
    match ty {
        CfgValueType::FourState { width } if width <= 64 => Slot::Narrow { width },
        CfgValueType::FourState { width } => {
            wide.push(width);
            Slot::Wide {
                index: (wide.len() - 1) as u32,
            }
        }
        CfgValueType::Integer => Slot::Integer,
        CfgValueType::Real => Slot::Real,
        CfgValueType::Effect => Slot::Effect,
        _ => Slot::Other,
    }
}
