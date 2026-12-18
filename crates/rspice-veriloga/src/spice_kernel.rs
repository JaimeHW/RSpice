//! Compiled SPICE behavioural expressions.
//!
//! A front end lowers each expression, with whatever derivative lanes it
//! needs, into a [`Kernel`] through a [`KernelBuilder`]. [`NativeKernels`]
//! compiles a batch of kernels into one executable image, and
//! [`wasm_module`] into one WebAssembly module. Neither knows SPICE syntax:
//! the builder's vocabulary is IEEE arithmetic, comparison, selection, and the
//! [`SpiceCall`] functions, whose bodies the expression VM and the derivative
//! evaluator share.
//!
//! A kernel reads node values, branch values and parameters, and reads and
//! writes a fourth array of variables, its outputs among them. Literals a
//! front end wants to vary without recompiling are parameters; constants are
//! folded into the code. Table functions read the caller's tables, which
//! [`NativeKernels::run`] binds for the call.

pub use crate::jit::spice::{
    KnotTable, Knots, LocalFunction, LookupFunction, ScaledOp, SpiceCall, SpiceFunction, SpiceRule,
    TableFunction, Tables, Wide, evaluate, with_tables,
};
pub use rspice_veriloga_runtime::spice_expr::{SpiceOp, SpiceWaveform};

use crate::jit::JitError;
use crate::jit::expr::{CompareOp, NativeOp, VoltageNode};
use crate::jit::plan_program::BlockProgram;
use crate::jit::ssa::{Program, ValueId, ValueType};
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;

/// An array element a kernel reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Input {
    /// A node value.
    Node(usize),
    /// A branch value.
    Branch(usize),
    /// A parameter: a literal the kernel does not fold.
    Parameter(usize),
    /// A variable: a value the caller writes before the call.
    Variable(usize),
}

/// An IEEE ordered comparison, yielding 1 or 0. Every comparison with a NaN
/// operand yields 0, except [`Comparison::NotEqual`], which yields 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Comparison {
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Equal,
    NotEqual,
}

/// A value in the kernel a [`KernelBuilder`] is building.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Value(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Node {
    Input(Input),
    Constant(u64),
    Add,
    Subtract,
    Multiply,
    Divide,
    Negate,
    Abs,
    Sqrt,
    Compare(Comparison),
    Select,
    Call(SpiceCall),
}

/// Builds one kernel. Identical operations on identical operands are built
/// once, so a front end may ask for a value as often as its rules name it.
#[derive(Debug, Default)]
pub struct KernelBuilder {
    /// Each value's operation and where its operands start in `operands`.
    nodes: Vec<(Node, u32)>,
    operands: Vec<Value>,
    /// The operations of at most three operands, by operation and operands,
    /// unused operands [`NO_OPERAND`]: interned without an allocation.
    interned: FxHashMap<(Node, [u32; 3]), Value>,
    /// The operations of more operands.
    interned_wide: FxHashMap<(Node, Box<[Value]>), Value>,
    outputs: Vec<Option<Value>>,
}

/// An unused operand of an interned operation: no value has this number.
const NO_OPERAND: u32 = u32::MAX;

impl KernelBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, node: Node, operands: &[Value]) -> Value {
        debug_assert_eq!(operands.len(), node.arity(), "{node:?}");
        for operand in operands {
            assert!(
                (operand.0 as usize) < self.nodes.len(),
                "{operand:?} is not a value of this kernel"
            );
        }
        let value = Value(
            u32::try_from(self.nodes.len())
                .ok()
                .filter(|&count| count != NO_OPERAND)
                .expect("a kernel's value count fits u32"),
        );
        if operands.len() <= 3 {
            let mut key = [NO_OPERAND; 3];
            for (slot, operand) in key.iter_mut().zip(operands) {
                *slot = operand.0;
            }
            match self.interned.entry((node, key)) {
                Entry::Occupied(existing) => return *existing.get(),
                Entry::Vacant(slot) => {
                    slot.insert(value);
                }
            }
        } else {
            let key = (node, Box::<[Value]>::from(operands));
            if let Some(existing) = self.interned_wide.get(&key) {
                return *existing;
            }
            self.interned_wide.insert(key, value);
        }
        let start = u32::try_from(self.operands.len()).expect("a kernel's operand count fits u32");
        self.operands.extend_from_slice(operands);
        self.nodes.push((node, start));
        value
    }

    /// The operands of value `index`.
    fn operands_of(&self, index: usize) -> &[Value] {
        let (node, start) = self.nodes[index];
        let start = start as usize;
        &self.operands[start..start + node.arity()]
    }

    pub fn input(&mut self, input: Input) -> Value {
        self.push(Node::Input(input), &[])
    }

    pub fn constant(&mut self, value: f64) -> Value {
        self.push(Node::Constant(value.to_bits()), &[])
    }

    /// The constant `value` is, if it is one.
    pub fn constant_value(&self, value: Value) -> Option<f64> {
        match self.nodes.get(value.0 as usize)?.0 {
            Node::Constant(bits) => Some(f64::from_bits(bits)),
            _ => None,
        }
    }

    pub fn add(&mut self, a: Value, b: Value) -> Value {
        self.push(Node::Add, &[a, b])
    }

    pub fn subtract(&mut self, a: Value, b: Value) -> Value {
        self.push(Node::Subtract, &[a, b])
    }

    pub fn multiply(&mut self, a: Value, b: Value) -> Value {
        self.push(Node::Multiply, &[a, b])
    }

    pub fn divide(&mut self, a: Value, b: Value) -> Value {
        self.push(Node::Divide, &[a, b])
    }

    pub fn negate(&mut self, a: Value) -> Value {
        self.push(Node::Negate, &[a])
    }

    /// `|a|`: `a` with its sign bit cleared.
    pub fn abs(&mut self, a: Value) -> Value {
        self.push(Node::Abs, &[a])
    }

    /// The IEEE square root.
    pub fn sqrt(&mut self, a: Value) -> Value {
        self.push(Node::Sqrt, &[a])
    }

    pub fn compare(&mut self, comparison: Comparison, a: Value, b: Value) -> Value {
        self.push(Node::Compare(comparison), &[a, b])
    }

    /// `then` where `condition` is nonzero (NaN included), else `otherwise`.
    /// Both are computed.
    pub fn select(&mut self, condition: Value, then: Value, otherwise: Value) -> Value {
        self.push(Node::Select, &[condition, then, otherwise])
    }

    /// Call `call` on `operands`, which must number its arity.
    pub fn call(&mut self, call: SpiceCall, operands: &[Value]) -> Value {
        assert_eq!(operands.len(), call.arity(), "{call:?}");
        self.push(Node::Call(call), operands)
    }

    /// Write `value` to output `slot`.
    pub fn output(&mut self, slot: usize, value: Value) {
        if self.outputs.len() <= slot {
            self.outputs.resize(slot + 1, None);
        }
        self.outputs[slot] = Some(value);
    }

    /// The kernel: the operations its outputs need, in the order they were
    /// built, then the output stores in slot order. Its program is built
    /// only when it is compiled: a shape already compiled needs none.
    pub fn finish(self) -> Result<Kernel, JitError> {
        let mut live = vec![false; self.nodes.len()];
        for value in self.outputs.iter().flatten() {
            live[value.0 as usize] = true;
        }
        for index in (0..self.nodes.len()).rev() {
            if live[index] {
                for operand in self.operands_of(index) {
                    live[operand.0 as usize] = true;
                }
            }
        }

        let mut extents = Extents::default();
        let mut shape = Vec::with_capacity(4 * self.nodes.len());
        let mut nodes = Vec::new();
        let mut operands = Vec::with_capacity(self.operands.len());
        // Each live value's position among the live values, which the shape
        // and the kernel name operands by.
        let mut position = vec![0_u32; self.nodes.len()];
        for (index, &(node, _)) in self.nodes.iter().enumerate() {
            if !live[index] {
                continue;
            }
            match node {
                Node::Input(input) => extents.read(input),
                Node::Call(call) => {
                    extents.tables |= matches!(
                        call.function(),
                        SpiceFunction::Table(..) | SpiceFunction::Lookup(_)
                    );
                }
                _ => {}
            }
            let node_operands = self.operands_of(index);
            shape.extend(node.shape_words());
            shape.push(node_operands.len() as u64);
            for operand in node_operands {
                let at = position[operand.0 as usize];
                shape.push(u64::from(at));
                operands.push(at);
            }
            position[index] = nodes.len() as u32;
            nodes.push(node);
        }
        let mut stores = Vec::new();
        for (slot, value) in self.outputs.iter().enumerate() {
            let Some(value) = value else {
                continue;
            };
            extents.variables = extents.variables.max(slot + 1);
            let at = position[value.0 as usize];
            shape.extend([u64::MAX, slot as u64, u64::from(at)]);
            stores.push((slot, at));
        }
        Ok(Kernel {
            nodes: nodes.into(),
            operands: operands.into(),
            stores: stores.into(),
            extents,
            shape: shape.into(),
        })
    }
}

impl Node {
    /// How many operands the node takes.
    fn arity(self) -> usize {
        match self {
            Node::Input(_) | Node::Constant(_) => 0,
            Node::Negate | Node::Abs | Node::Sqrt => 1,
            Node::Add | Node::Subtract | Node::Multiply | Node::Divide | Node::Compare(_) => 2,
            Node::Select => 3,
            Node::Call(call) => call.arity(),
        }
    }

    /// The native operation the node compiles to.
    fn op(self) -> NativeOp {
        match self {
            Node::Input(Input::Node(index)) => NativeOp::LoadVoltage {
                pos: VoltageNode::Terminal(index),
                neg: VoltageNode::Ground,
            },
            Node::Input(Input::Branch(index)) => NativeOp::LoadVoltage {
                pos: VoltageNode::Internal(index),
                neg: VoltageNode::Ground,
            },
            Node::Input(Input::Parameter(index)) => NativeOp::LoadParam(index),
            Node::Input(Input::Variable(index)) => NativeOp::LoadVariable(index),
            Node::Constant(bits) => NativeOp::Const(f64::from_bits(bits)),
            Node::Add => NativeOp::Add,
            Node::Subtract => NativeOp::Sub,
            Node::Multiply => NativeOp::Mul,
            Node::Divide => NativeOp::Div,
            Node::Negate => NativeOp::Neg,
            Node::Abs => NativeOp::Abs,
            Node::Sqrt => NativeOp::Sqrt,
            Node::Compare(comparison) => NativeOp::Compare(match comparison {
                Comparison::Less => CompareOp::Lt,
                Comparison::LessEqual => CompareOp::Le,
                Comparison::Greater => CompareOp::Gt,
                Comparison::GreaterEqual => CompareOp::Ge,
                Comparison::Equal => CompareOp::Eq,
                Comparison::NotEqual => CompareOp::Ne,
            }),
            Node::Select => NativeOp::IfElse,
            Node::Call(call) => NativeOp::SpiceCall(call),
        }
    }

    /// The node as words a kernel's shape is compared by.
    fn shape_words(self) -> [u64; 2] {
        match self {
            Node::Input(Input::Node(index)) => [0, index as u64],
            Node::Input(Input::Branch(index)) => [1, index as u64],
            Node::Input(Input::Parameter(index)) => [2, index as u64],
            Node::Input(Input::Variable(index)) => [3, index as u64],
            Node::Constant(bits) => [4, bits],
            Node::Add => [5, 0],
            Node::Subtract => [6, 0],
            Node::Multiply => [7, 0],
            Node::Divide => [8, 0],
            Node::Negate => [9, 0],
            Node::Abs => [10, 0],
            Node::Sqrt => [11, 0],
            Node::Compare(comparison) => [12, comparison as u64],
            Node::Select => [13, 0],
            Node::Call(call) => [
                14,
                u64::from(call.function().code()) | ((call.arity() as u64) << 32),
            ],
        }
    }
}

/// How many elements of each array a kernel reads or writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Extents {
    nodes: usize,
    branches: usize,
    parameters: usize,
    variables: usize,
    /// Whether a call reads the caller's tables.
    tables: bool,
}

impl Extents {
    fn read(&mut self, input: Input) {
        match input {
            Input::Node(index) => self.nodes = self.nodes.max(index + 1),
            Input::Branch(index) => self.branches = self.branches.max(index + 1),
            Input::Parameter(index) => self.parameters = self.parameters.max(index + 1),
            Input::Variable(index) => self.variables = self.variables.max(index + 1),
        }
    }
}

/// A built kernel, ready to compile.
#[derive(Debug, Clone)]
pub struct Kernel {
    /// The operations its outputs need, in order.
    nodes: Box<[Node]>,
    /// Their operands, in order: positions in `nodes`.
    operands: Box<[u32]>,
    /// Each output's slot and the position of its value.
    stores: Box<[(usize, u32)]>,
    extents: Extents,
    shape: Box<[u64]>,
}

impl Kernel {
    /// How many node values the kernel reads.
    pub fn node_count(&self) -> usize {
        self.extents.nodes
    }

    /// How many branch values the kernel reads.
    pub fn branch_count(&self) -> usize {
        self.extents.branches
    }

    /// How many parameters the kernel reads.
    pub fn parameter_count(&self) -> usize {
        self.extents.parameters
    }

    /// How many variables the kernel reads or writes.
    pub fn variable_count(&self) -> usize {
        self.extents.variables
    }

    /// The kernel's operations, operands and outputs as words: two kernels of
    /// equal shape compile to the same code.
    pub fn shape(&self) -> &[u64] {
        &self.shape
    }

    /// How many operations the kernel performs: its values and its stores,
    /// or a return of zero when it stores nothing.
    pub fn operation_count(&self) -> usize {
        self.nodes.len() + self.stores.len().max(1)
    }

    /// The kernel as a program the back ends compile: its operations, then
    /// its stores, returning the last of them, or zero when it stores
    /// nothing. A value's position among the operations is its SSA value.
    fn program(&self) -> Result<BlockProgram, JitError> {
        let mut operands = self.operands.iter();
        let mut instructions = Vec::with_capacity(self.operation_count());
        for &node in self.nodes.iter() {
            let node_operands = operands
                .by_ref()
                .take(node.arity())
                .map(|&at| ValueId::new(at as usize))
                .collect::<Result<Box<[_]>, _>>()?;
            instructions.push((node.op(), node_operands, ValueType::F64));
        }
        for &(slot, at) in self.stores.iter() {
            let source = ValueId::new(at as usize)?;
            instructions.push((
                NativeOp::StoreVariable(slot),
                Box::from([source]),
                ValueType::F64,
            ));
        }
        if self.stores.is_empty() {
            instructions.push((NativeOp::Const(0.0), Box::default(), ValueType::F64));
        }
        let result = ValueId::new(instructions.len() - 1)?;
        Ok(BlockProgram::adopt_stateless(Program::straight_line(
            instructions,
            result,
        )?))
    }
}

/// The arrays one kernel call reads and writes.
#[derive(Debug)]
pub struct Arrays<'a> {
    pub nodes: &'a [f64],
    pub branches: &'a [f64],
    pub parameters: &'a [f64],
    /// The variables: the kernel reads its inputs and writes its outputs here.
    pub variables: &'a mut [f64],
    pub tables: Tables<'a>,
}

/// Why a kernel call did not compute a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunError {
    /// An array is shorter than the kernel reads or writes; nothing ran.
    Short,
    /// The kernel ran, but a checked call left the ordinary doubles: the
    /// outputs no checked call reaches are valid, the rest are not.
    Wide,
}

#[cfg(feature = "native")]
pub use native::NativeKernels;

#[cfg(feature = "native")]
mod native {
    use super::{Arrays, Extents, Kernel, RunError};
    use crate::jit::JitError;
    use crate::jit::plan_program::BlockProgram;
    use crate::native::EvalContext;
    use crate::native::runtime::ExecutableMemory;
    use std::cell::RefCell;

    type Entry = unsafe extern "C" fn(*const EvalContext, *mut f64) -> f64;

    thread_local! {
        /// The context every kernel on this thread runs in: bound to the
        /// caller's arrays for one call, and unbound again after it.
        static CONTEXT: RefCell<EvalContext> = RefCell::new(EvalContext::unbound());
    }

    /// Kernels compiled into one executable image.
    pub struct NativeKernels {
        entries: Vec<(Entry, Extents)>,
        // Owns the code the entries point into.
        memory: ExecutableMemory,
    }

    impl std::fmt::Debug for NativeKernels {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("NativeKernels")
                .field("kernels", &self.entries.len())
                .finish()
        }
    }

    impl NativeKernels {
        /// Compile `kernels` for this machine, in order.
        pub fn compile(kernels: &[&Kernel]) -> Result<Self, JitError> {
            let programs = kernels
                .iter()
                .map(|kernel| kernel.program())
                .collect::<Result<Vec<_>, _>>()?;
            let programs = programs.iter().map(BlockProgram::ssa).collect::<Vec<_>>();
            #[cfg(target_arch = "x86_64")]
            let (memory, starts) = crate::native::x64::publish_spice_kernels(&programs)?;
            #[cfg(target_arch = "aarch64")]
            let (memory, starts) = crate::native::aarch64::publish_spice_kernels(&programs)?;
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            return Err(JitError::UnsupportedTarget {
                target: std::env::consts::ARCH.into(),
                reason: "compiled SPICE expressions need an x86-64 or AArch64 host".into(),
            });
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            {
                let entries = kernels
                    .iter()
                    .zip(starts)
                    .map(|(kernel, start)| {
                        let pointer = memory.ptr_at(start)?;
                        // SAFETY: `start` is a value function's entry in an
                        // image this object owns, with this signature.
                        let entry = unsafe { std::mem::transmute::<*const u8, Entry>(pointer) };
                        Ok((entry, kernel.extents))
                    })
                    .collect::<Result<Vec<_>, JitError>>()?;
                Ok(Self { entries, memory })
            }
        }

        pub fn len(&self) -> usize {
            self.entries.len()
        }

        pub fn is_empty(&self) -> bool {
            self.entries.is_empty()
        }

        /// The bytes of executable memory the image holds.
        pub fn code_bytes(&self) -> usize {
            self.memory.len()
        }

        /// Run kernel `index` on the arrays, with their tables bound.
        ///
        /// # Panics
        ///
        /// When `index` names no kernel.
        #[inline]
        pub fn run(&self, index: usize, arrays: Arrays<'_>) -> Result<(), RunError> {
            let (entry, extents) = self.entries[index];
            let Arrays {
                nodes,
                branches,
                parameters,
                variables,
                tables,
            } = arrays;
            if nodes.len() < extents.nodes
                || branches.len() < extents.branches
                || parameters.len() < extents.parameters
                || variables.len() < extents.variables
            {
                return Err(RunError::Short);
            }
            let mut call = move || {
                CONTEXT.with(|context| {
                    let mut context = context.borrow_mut();
                    context.voltages = nodes.as_ptr();
                    context.internal_voltages = branches.as_ptr();
                    context.params = parameters.as_ptr();
                    // SAFETY: the context is bound to arrays at least as long
                    // as the kernel reads, and `variables` as long as it
                    // reads and writes.
                    unsafe { entry(&*context, variables.as_mut_ptr()) };
                    context.voltages = std::ptr::null();
                    context.internal_voltages = std::ptr::null();
                    context.params = std::ptr::null();
                    if context.runtime_status.failed() {
                        context.runtime_status.clear();
                        Err(RunError::Wide)
                    } else {
                        Ok(())
                    }
                })
            };
            // Binding the tables costs two thread-local writes; a kernel
            // that reads none skips them.
            if extents.tables {
                crate::jit::spice::with_tables(tables, &mut call)
            } else {
                call()
            }
        }
    }
}

/// `kernels` as one WebAssembly module, the n-th kernel exported as
/// `rspice_wasm_jit_value_{n:08x}` under the JIT's frame ABI: node values as
/// terminal voltages, branch values as internal voltages, parameters, and
/// variables. Its table calls read the tables the host binds with
/// [`with_tables`] around the call.
#[cfg(feature = "wasm-jit")]
pub fn wasm_module(kernels: &[&Kernel]) -> Result<Vec<u8>, crate::wasm_jit::WasmJitError> {
    let programs = kernels
        .iter()
        .map(|kernel| kernel.program())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| crate::wasm_jit::WasmJitError::Encoding(error.to_string()))?;
    crate::wasm_jit::emit_spice_module(&programs.iter().collect::<Vec<_>>())
}

#[cfg(test)]
#[path = "spice_kernel/tests.rs"]
pub(crate) mod tests;
