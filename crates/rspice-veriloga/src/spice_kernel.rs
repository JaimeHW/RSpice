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
//! [`NativeKernels::run`] binds for the call. A table of more computed
//! knots than [`OPERAND_KNOTS`] reads them from variables after every other
//! the kernel reads or writes, where the kernel stores each knot as it
//! computes it; [`Kernel::variable_count`] counts those too.

pub use crate::jit::spice::{
    ExtendedFunction, KnotTable, Knots, LocalFunction, LookupFunction, Part, ScaledOp, SpiceCall,
    SpiceFunction, SpiceRule, TableFunction, Tables, Wide, evaluate, with_tables,
};
pub use rspice_veriloga_runtime::spice_expr::{JetOp, SpiceOp, SpiceWaveform};

pub use crate::jit::JitError;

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

/// The most operands a table of computed knots takes as operands. A call's
/// operands are all live until it is made, and each back end copies them
/// into an argument array on the stack, so the stack a call of operands
/// needs grows with its table. A table of more reads its knots from the
/// variables, where the kernel stores each knot as soon as it computes it.
pub const OPERAND_KNOTS: usize = 16;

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
        // The first variable no input or output is: wide tables' knots go
        // from there, one run of variables for each distinct list of knots,
        // which a table and its derivative share.
        let mut free = self.outputs.len();
        for (index, &(node, _)) in self.nodes.iter().enumerate() {
            if let Node::Input(Input::Variable(slot)) = node
                && live[index]
            {
                free = free.max(slot + 1);
            }
        }
        let mut regions: FxHashMap<Box<[u32]>, usize> = FxHashMap::default();
        let mut spills = Vec::new();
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
            let ats = node_operands
                .iter()
                .map(|operand| position[operand.0 as usize]);
            shape.extend(ats.clone().map(u64::from));
            let node = match node {
                Node::Call(call) if call.arity() > OPERAND_KNOTS => {
                    match call.knots_in_variables() {
                        Some((in_variables, leading)) => {
                            let ats = ats.collect::<Vec<u32>>();
                            let (leading, knots) = ats.split_at(leading);
                            let first = *regions.entry(knots.into()).or_insert_with(|| {
                                let first = free;
                                spills.extend(
                                    knots
                                        .iter()
                                        .enumerate()
                                        .map(|(offset, &at)| (at, first + offset)),
                                );
                                free += knots.len();
                                first
                            });
                            // The call reads where its knots are, then `x`.
                            for value in [first, knots.len()] {
                                operands.push(nodes.len() as u32);
                                nodes.push(Node::Constant((value as f64).to_bits()));
                            }
                            operands.extend_from_slice(leading);
                            Node::Call(in_variables)
                        }
                        None => {
                            operands.extend(ats);
                            node
                        }
                    }
                }
                _ => {
                    operands.extend(ats);
                    node
                }
            };
            position[index] = nodes.len() as u32;
            nodes.push(node);
        }
        extents.variables = extents.variables.max(free);
        spills.sort_unstable();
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
            spills: spills.into(),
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
    /// Each knot a wide table reads from the variables: the position of its
    /// value, and the variable the kernel stores it in as soon as it is
    /// computed, in position order.
    spills: Box<[(u32, usize)]>,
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

    /// How many operations the kernel performs: its values, the stores of
    /// wide tables' knots, and its output stores, or a return of zero when
    /// it stores nothing.
    pub fn operation_count(&self) -> usize {
        self.nodes.len() + self.spills.len() + self.stores.len().max(1)
    }

    /// The kernel as a program the back ends compile: its operations, each
    /// knot of a wide table stored right after it is computed, then its
    /// output stores, returning the last of them, or zero when it stores
    /// nothing.
    fn program(&self) -> Result<BlockProgram, JitError> {
        let mut operands = self.operands.iter();
        let mut spills = self.spills.iter().peekable();
        let mut instructions = Vec::with_capacity(self.operation_count());
        // Each position's SSA value.
        let mut ids = Vec::with_capacity(self.nodes.len());
        for (position, &node) in self.nodes.iter().enumerate() {
            let node_operands = operands
                .by_ref()
                .take(node.arity())
                .map(|&at| ids[at as usize])
                .collect::<Box<[ValueId]>>();
            let id = ValueId::new(instructions.len())?;
            ids.push(id);
            instructions.push((node.op(), node_operands, ValueType::F64));
            while let Some(&(_, slot)) = spills.next_if(|&&(at, _)| at as usize == position) {
                instructions.push((
                    NativeOp::StoreVariable(slot),
                    Box::from([id]),
                    ValueType::F64,
                ));
            }
        }
        for &(slot, at) in self.stores.iter() {
            instructions.push((
                NativeOp::StoreVariable(slot),
                Box::from([ids[at as usize]]),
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

    /// What `entry` damaged of the state the Windows x64 calling convention
    /// makes nonvolatile, one bit each in [`CHECKED_STATE`] order. Each
    /// nonvolatile register is loaded with a sentinel before the call and
    /// compared after it; sixteen words above the shadow space the callee
    /// owns hold a canary, so a write above it is caught too; and MXCSR's
    /// control bits, the x87 control word and the direction flag must come
    /// back as they went in. Everything is restored after the comparison. Debug builds call
    /// every kernel through this, so every test that runs a kernel holds the
    /// code generator to the calling convention.
    #[cfg(all(debug_assertions, target_arch = "x86_64", windows))]
    unsafe fn call_checked(entry: Entry, context: *const EvalContext, variables: *mut f64) -> u64 {
        let mut saved = [0_u128; 10];
        let damaged: u64;
        // SAFETY: every nonvolatile register is saved before it is loaded
        // with a sentinel and restored after the comparison, the call is
        // made on a 16-byte aligned stack with its shadow space, and the
        // arguments are those `entry` takes.
        unsafe {
            std::arch::asm!(
                "push rbx",
                "push rbp",
                "push rsi",
                "push rdi",
                "push r12",
                "push r13",
                "push r14",
                "push r15",
                "movdqu [r9 + 0], xmm6",
                "movdqu [r9 + 16], xmm7",
                "movdqu [r9 + 32], xmm8",
                "movdqu [r9 + 48], xmm9",
                "movdqu [r9 + 64], xmm10",
                "movdqu [r9 + 80], xmm11",
                "movdqu [r9 + 96], xmm12",
                "movdqu [r9 + 112], xmm13",
                "movdqu [r9 + 128], xmm14",
                "movdqu [r9 + 144], xmm15",
                "push r9",
                "mov rax, rsp",
                "and rsp, -16",
                "push rax",
                // The shadow space, sixteen words of canary, the stack
                // pointer the call must return with, then MXCSR and the x87
                // control word before and after it.
                "sub rsp, 184",
                "mov [rsp + 160], rsp",
                "stmxcsr dword ptr [rsp + 168]",
                "fnstcw word ptr [rsp + 172]",
                "mov rax, 0x5a5a0013579bdf30",
                "mov qword ptr [rsp + 32], rax",
                "mov qword ptr [rsp + 40], rax",
                "mov qword ptr [rsp + 48], rax",
                "mov qword ptr [rsp + 56], rax",
                "mov qword ptr [rsp + 64], rax",
                "mov qword ptr [rsp + 72], rax",
                "mov qword ptr [rsp + 80], rax",
                "mov qword ptr [rsp + 88], rax",
                "mov qword ptr [rsp + 96], rax",
                "mov qword ptr [rsp + 104], rax",
                "mov qword ptr [rsp + 112], rax",
                "mov qword ptr [rsp + 120], rax",
                "mov qword ptr [rsp + 128], rax",
                "mov qword ptr [rsp + 136], rax",
                "mov qword ptr [rsp + 144], rax",
                "mov qword ptr [rsp + 152], rax",
                "mov rbx, 0x5a5a0013579bdf00",
                "mov rbp, 0x5a5a0013579bdf01",
                "mov rsi, 0x5a5a0013579bdf02",
                "mov rdi, 0x5a5a0013579bdf03",
                "mov r12, 0x5a5a0013579bdf04",
                "mov r13, 0x5a5a0013579bdf05",
                "mov r14, 0x5a5a0013579bdf06",
                "mov r15, 0x5a5a0013579bdf07",
                "mov rax, 0x5a5a0013579bdf10",
                "movq xmm6, rax",
                "mov rax, 0x5a5a0013579bdf11",
                "pinsrq xmm6, rax, 1",
                "mov rax, 0x5a5a0013579bdf12",
                "movq xmm7, rax",
                "mov rax, 0x5a5a0013579bdf13",
                "pinsrq xmm7, rax, 1",
                "mov rax, 0x5a5a0013579bdf14",
                "movq xmm8, rax",
                "mov rax, 0x5a5a0013579bdf15",
                "pinsrq xmm8, rax, 1",
                "mov rax, 0x5a5a0013579bdf16",
                "movq xmm9, rax",
                "mov rax, 0x5a5a0013579bdf17",
                "pinsrq xmm9, rax, 1",
                "mov rax, 0x5a5a0013579bdf18",
                "movq xmm10, rax",
                "mov rax, 0x5a5a0013579bdf19",
                "pinsrq xmm10, rax, 1",
                "mov rax, 0x5a5a0013579bdf1a",
                "movq xmm11, rax",
                "mov rax, 0x5a5a0013579bdf1b",
                "pinsrq xmm11, rax, 1",
                "mov rax, 0x5a5a0013579bdf1c",
                "movq xmm12, rax",
                "mov rax, 0x5a5a0013579bdf1d",
                "pinsrq xmm12, rax, 1",
                "mov rax, 0x5a5a0013579bdf1e",
                "movq xmm13, rax",
                "mov rax, 0x5a5a0013579bdf1f",
                "pinsrq xmm13, rax, 1",
                "mov rax, 0x5a5a0013579bdf20",
                "movq xmm14, rax",
                "mov rax, 0x5a5a0013579bdf21",
                "pinsrq xmm14, rax, 1",
                "mov rax, 0x5a5a0013579bdf22",
                "movq xmm15, rax",
                "mov rax, 0x5a5a0013579bdf23",
                "pinsrq xmm15, rax, 1",
                "call r8",
                "xor r10, r10",
                "cmp rsp, [rsp + 160]",
                "je 2f",
                "bts r10, 0",
                "2:",
                "mov r11, 0x5a5a0013579bdf30",
                "cmp qword ptr [rsp + 32], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 40], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 48], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 56], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 64], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 72], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 80], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 88], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 96], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 104], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 112], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 120], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 128], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 136], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 144], r11",
                "jne 40f",
                "cmp qword ptr [rsp + 152], r11",
                "jne 40f",
                "jmp 42f",
                "40:",
                "bts r10, 29",
                "42:",
                // MXCSR's control bits only: its exception flags are the
                // callee's to set.
                "stmxcsr dword ptr [rsp + 176]",
                "mov r11d, dword ptr [rsp + 176]",
                "xor r11d, dword ptr [rsp + 168]",
                "and r11d, 0xffc0",
                "jz 43f",
                "bts r10, 30",
                "43:",
                "fnstcw word ptr [rsp + 180]",
                "mov r11w, word ptr [rsp + 180]",
                "cmp r11w, word ptr [rsp + 172]",
                "je 44f",
                "bts r10, 31",
                "44:",
                "pushfq",
                "pop r11",
                "bt r11, 10",
                "jnc 45f",
                "bts r10, 32",
                "45:",
                "cld",
                "ldmxcsr dword ptr [rsp + 168]",
                "fldcw word ptr [rsp + 172]",
                "add rsp, 184",
                "pop rsp",
                "mov r11, 0x5a5a0013579bdf00",
                "cmp rbx, r11",
                "je 3f",
                "bts r10, 1",
                "3:",
                "mov r11, 0x5a5a0013579bdf01",
                "cmp rbp, r11",
                "je 4f",
                "bts r10, 2",
                "4:",
                "mov r11, 0x5a5a0013579bdf02",
                "cmp rsi, r11",
                "je 5f",
                "bts r10, 3",
                "5:",
                "mov r11, 0x5a5a0013579bdf03",
                "cmp rdi, r11",
                "je 6f",
                "bts r10, 4",
                "6:",
                "mov r11, 0x5a5a0013579bdf04",
                "cmp r12, r11",
                "je 7f",
                "bts r10, 5",
                "7:",
                "mov r11, 0x5a5a0013579bdf05",
                "cmp r13, r11",
                "je 8f",
                "bts r10, 6",
                "8:",
                "mov r11, 0x5a5a0013579bdf06",
                "cmp r14, r11",
                "je 9f",
                "bts r10, 7",
                "9:",
                "mov r11, 0x5a5a0013579bdf07",
                "cmp r15, r11",
                "je 12f",
                "bts r10, 8",
                "12:",
                "movq r11, xmm6",
                "mov rax, 0x5a5a0013579bdf10",
                "cmp r11, rax",
                "je 13f",
                "bts r10, 9",
                "13:",
                "pextrq r11, xmm6, 1",
                "mov rax, 0x5a5a0013579bdf11",
                "cmp r11, rax",
                "je 14f",
                "bts r10, 10",
                "14:",
                "movq r11, xmm7",
                "mov rax, 0x5a5a0013579bdf12",
                "cmp r11, rax",
                "je 15f",
                "bts r10, 11",
                "15:",
                "pextrq r11, xmm7, 1",
                "mov rax, 0x5a5a0013579bdf13",
                "cmp r11, rax",
                "je 16f",
                "bts r10, 12",
                "16:",
                "movq r11, xmm8",
                "mov rax, 0x5a5a0013579bdf14",
                "cmp r11, rax",
                "je 17f",
                "bts r10, 13",
                "17:",
                "pextrq r11, xmm8, 1",
                "mov rax, 0x5a5a0013579bdf15",
                "cmp r11, rax",
                "je 18f",
                "bts r10, 14",
                "18:",
                "movq r11, xmm9",
                "mov rax, 0x5a5a0013579bdf16",
                "cmp r11, rax",
                "je 19f",
                "bts r10, 15",
                "19:",
                "pextrq r11, xmm9, 1",
                "mov rax, 0x5a5a0013579bdf17",
                "cmp r11, rax",
                "je 20f",
                "bts r10, 16",
                "20:",
                "movq r11, xmm10",
                "mov rax, 0x5a5a0013579bdf18",
                "cmp r11, rax",
                "je 21f",
                "bts r10, 17",
                "21:",
                "pextrq r11, xmm10, 1",
                "mov rax, 0x5a5a0013579bdf19",
                "cmp r11, rax",
                "je 22f",
                "bts r10, 18",
                "22:",
                "movq r11, xmm11",
                "mov rax, 0x5a5a0013579bdf1a",
                "cmp r11, rax",
                "je 23f",
                "bts r10, 19",
                "23:",
                "pextrq r11, xmm11, 1",
                "mov rax, 0x5a5a0013579bdf1b",
                "cmp r11, rax",
                "je 24f",
                "bts r10, 20",
                "24:",
                "movq r11, xmm12",
                "mov rax, 0x5a5a0013579bdf1c",
                "cmp r11, rax",
                "je 25f",
                "bts r10, 21",
                "25:",
                "pextrq r11, xmm12, 1",
                "mov rax, 0x5a5a0013579bdf1d",
                "cmp r11, rax",
                "je 26f",
                "bts r10, 22",
                "26:",
                "movq r11, xmm13",
                "mov rax, 0x5a5a0013579bdf1e",
                "cmp r11, rax",
                "je 27f",
                "bts r10, 23",
                "27:",
                "pextrq r11, xmm13, 1",
                "mov rax, 0x5a5a0013579bdf1f",
                "cmp r11, rax",
                "je 28f",
                "bts r10, 24",
                "28:",
                "movq r11, xmm14",
                "mov rax, 0x5a5a0013579bdf20",
                "cmp r11, rax",
                "je 29f",
                "bts r10, 25",
                "29:",
                "pextrq r11, xmm14, 1",
                "mov rax, 0x5a5a0013579bdf21",
                "cmp r11, rax",
                "je 30f",
                "bts r10, 26",
                "30:",
                "movq r11, xmm15",
                "mov rax, 0x5a5a0013579bdf22",
                "cmp r11, rax",
                "je 31f",
                "bts r10, 27",
                "31:",
                "pextrq r11, xmm15, 1",
                "mov rax, 0x5a5a0013579bdf23",
                "cmp r11, rax",
                "je 32f",
                "bts r10, 28",
                "32:",
                "pop r9",
                "movdqu xmm6, [r9 + 0]",
                "movdqu xmm7, [r9 + 16]",
                "movdqu xmm8, [r9 + 32]",
                "movdqu xmm9, [r9 + 48]",
                "movdqu xmm10, [r9 + 64]",
                "movdqu xmm11, [r9 + 80]",
                "movdqu xmm12, [r9 + 96]",
                "movdqu xmm13, [r9 + 112]",
                "movdqu xmm14, [r9 + 128]",
                "movdqu xmm15, [r9 + 144]",
                "pop r15",
                "pop r14",
                "pop r13",
                "pop r12",
                "pop rdi",
                "pop rsi",
                "pop rbp",
                "pop rbx",
                in("r8") entry,
                in("rcx") context,
                in("rdx") variables,
                in("r9") saved.as_mut_ptr(),
                out("r10") damaged,
                clobber_abi("C"),
            );
        }
        damaged
    }

    /// The state [`call_checked`] reports, by bit.
    #[cfg(all(debug_assertions, target_arch = "x86_64", windows))]
    const CHECKED_STATE: [&str; 33] = [
        "the stack pointer",
        "rbx",
        "rbp",
        "rsi",
        "rdi",
        "r12",
        "r13",
        "r14",
        "r15",
        "xmm6 low",
        "xmm6 high",
        "xmm7 low",
        "xmm7 high",
        "xmm8 low",
        "xmm8 high",
        "xmm9 low",
        "xmm9 high",
        "xmm10 low",
        "xmm10 high",
        "xmm11 low",
        "xmm11 high",
        "xmm12 low",
        "xmm12 high",
        "xmm13 low",
        "xmm13 high",
        "xmm14 low",
        "xmm14 high",
        "xmm15 low",
        "xmm15 high",
        "the stack above the return address",
        "MXCSR",
        "the x87 control word",
        "the direction flag",
    ];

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
            let variable_count = variables.len();
            let variables = variables.as_mut_ptr();
            let call = move || {
                CONTEXT.with(|context| {
                    let mut context = context.borrow_mut();
                    context.voltages = nodes.as_ptr();
                    context.internal_voltages = branches.as_ptr();
                    context.params = parameters.as_ptr();
                    #[cfg(not(all(debug_assertions, target_arch = "x86_64", windows)))]
                    // SAFETY: the context is bound to arrays at least as long
                    // as the kernel reads, and `variables` as long as it
                    // reads and writes.
                    unsafe {
                        entry(&*context, variables)
                    };
                    #[cfg(all(debug_assertions, target_arch = "x86_64", windows))]
                    {
                        // SAFETY: as above.
                        let damaged = unsafe { call_checked(entry, &*context, variables) };
                        assert!(
                            damaged == 0,
                            "a compiled expression kernel did not preserve {:?}",
                            CHECKED_STATE
                                .iter()
                                .enumerate()
                                .filter(|&(bit, _)| damaged & (1 << bit) != 0)
                                .map(|(_, name)| *name)
                                .collect::<Vec<_>>()
                        );
                    }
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
            // Binding the tables, and the variables a wide table reads its
            // knots from, costs two thread-local writes; a kernel that
            // reads no table skips them.
            if extents.tables {
                crate::jit::spice::with_tables_and_variables(
                    tables,
                    variables.cast_const(),
                    variable_count,
                    call,
                )
            } else {
                call()
            }
        }
    }

    #[cfg(all(test, debug_assertions, target_arch = "x86_64", windows))]
    #[test]
    fn the_register_check_reports_what_a_kernel_damages() {
        let damaged = |code: &[u8]| {
            let memory = ExecutableMemory::allocate(code).expect("allocate the code");
            let pointer = memory.ptr_at(0).expect("the code's entry");
            // SAFETY: each body below reads no argument, and returns.
            let entry = unsafe { std::mem::transmute::<*const u8, Entry>(pointer) };
            // SAFETY: as above.
            unsafe { call_checked(entry, std::ptr::null(), std::ptr::null_mut()) }
        };
        let bit = |name: &str| {
            1 << CHECKED_STATE
                .iter()
                .position(|&checked| checked == name)
                .expect("a checked register")
        };
        // ret
        assert_eq!(damaged(&[0xC3]), 0);
        // xor ebx, ebx; ret
        assert_eq!(damaged(&[0x31, 0xDB, 0xC3]), bit("rbx"));
        // mov rsi, rdx; ret
        assert_eq!(damaged(&[0x48, 0x89, 0xD6, 0xC3]), bit("rsi"));
        // movsd xmm9, xmm0; ret
        assert_eq!(
            damaged(&[0xF2, 0x44, 0x0F, 0x10, 0xC8, 0xC3]),
            bit("xmm9 low")
        );
        // movlhps xmm12, xmm0; ret
        assert_eq!(damaged(&[0x44, 0x0F, 0x16, 0xE0, 0xC3]), bit("xmm12 high"));
        // The shadow space is the callee's: mov [rsp + 8], rcx; mov [rsp +
        // 32], rcx; ret
        assert_eq!(
            damaged(&[
                0x48, 0x89, 0x4C, 0x24, 0x08, 0x48, 0x89, 0x4C, 0x24, 0x20, 0xC3
            ]),
            0
        );
        // The word above it, and up to the twentieth above the return
        // address: mov [rsp + 8 * word], rax; ret
        for word in [5_u32, 7, 15, 16, 20] {
            let [b0, b1, b2, b3] = (8 * word).to_le_bytes();
            assert_eq!(
                damaged(&[0x48, 0x89, 0x84, 0x24, b0, b1, b2, b3, 0xC3]),
                bit("the stack above the return address"),
                "word {word}"
            );
        }
        // stmxcsr [rsp + 8]; or dword [rsp + 8], 0x6000; ldmxcsr [rsp + 8]; ret
        assert_eq!(
            damaged(&[
                0x0F, 0xAE, 0x5C, 0x24, 0x08, 0x81, 0x4C, 0x24, 0x08, 0x00, 0x60, 0x00, 0x00, 0x0F,
                0xAE, 0x54, 0x24, 0x08, 0xC3
            ]),
            bit("MXCSR")
        );
        // fnstcw [rsp + 8]; or word [rsp + 8], 0x0c00; fldcw [rsp + 8]; ret
        assert_eq!(
            damaged(&[
                0xD9, 0x7C, 0x24, 0x08, 0x66, 0x81, 0x4C, 0x24, 0x08, 0x00, 0x0C, 0xD9, 0x6C, 0x24,
                0x08, 0xC3
            ]),
            bit("the x87 control word")
        );
        // std; ret
        assert_eq!(damaged(&[0xFD, 0xC3]), bit("the direction flag"));
        // Each check restored what it found damaged.
        assert_eq!(damaged(&[0xC3]), 0);
    }
}

#[cfg(feature = "wasm-jit")]
pub use wasm::WasmKernels;

#[cfg(feature = "wasm-jit")]
mod wasm {
    #[cfg(target_arch = "wasm32")]
    use super::{Arrays, RunError};
    use super::{Extents, Kernel};
    use crate::jit::JitError;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Kernels compiled into one WebAssembly module, in order, which the
    /// browser worker installs synchronously when they compile, wherever the
    /// solver compiles them: at a circuit build or during an analysis.
    pub struct WasmKernels {
        module: Box<[u8]>,
        /// The module's digest, by which the worker caches it: two modules
        /// of the same bytes are the same kernels.
        cache_key: Box<str>,
        extents: Box<[Extents]>,
        /// What the kernels were compiled for, as a failed call names them.
        owners: Box<[&'static str]>,
        /// The worker's handle for the installed module.
        handle: AtomicU32,
    }

    impl std::fmt::Debug for WasmKernels {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WasmKernels")
                .field("kernels", &self.extents.len())
                .field("owners", &self.owners)
                .field("module", &self.cache_key)
                .field("handle", &self.handle.load(Ordering::Relaxed))
                .finish()
        }
    }

    impl WasmKernels {
        /// Whether this host installs kernel modules: a browser worker whose
        /// WebAssembly JIT qualified. Nothing else compiles them, and keeps
        /// the evaluator, as every unqualified host does.
        pub fn available() -> bool {
            #[cfg(target_arch = "wasm32")]
            {
                crate::wasm_jit::kernel_installer_present()
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                false
            }
        }

        /// Compile `kernels`, the expressions of `owners`, into one module, in
        /// order, and install it in the browser worker.
        pub fn compile(kernels: &[&Kernel], owners: &[&'static str]) -> Result<Self, JitError> {
            let module = super::wasm_module(kernels)
                .map_err(|error| JitError::Encoding {
                    model: "behavioural expressions".into(),
                    detail: error.to_string().into(),
                })?
                .into_boxed_slice();
            let cache_key = blake3::hash(&module).to_hex().to_string().into_boxed_str();
            let mut owners = owners.to_vec();
            owners.sort_unstable();
            owners.dedup();
            let kernels = Self {
                module,
                cache_key,
                extents: kernels.iter().map(|kernel| kernel.extents).collect(),
                owners: owners.into_boxed_slice(),
                handle: AtomicU32::new(0),
            };
            #[cfg(target_arch = "wasm32")]
            kernels.handle.store(
                kernels
                    .install()
                    .map_err(|detail| JitError::ExecutableMemory {
                        detail: format!(
                            "the browser did not install the compiled module: {detail}"
                        )
                        .into(),
                    })?,
                Ordering::Relaxed,
            );
            Ok(kernels)
        }

        pub fn len(&self) -> usize {
            self.extents.len()
        }

        pub fn is_empty(&self) -> bool {
            self.extents.is_empty()
        }

        /// The bytes of the module.
        pub fn code_bytes(&self) -> usize {
            self.module.len()
        }

        /// The module's identity in the worker.
        pub fn cache_key(&self) -> &str {
            &self.cache_key
        }

        /// Install the module in the worker, and the handle its calls name.
        #[cfg(target_arch = "wasm32")]
        fn install(&self) -> Result<u32, String> {
            let kernels = u32::try_from(self.extents.len())
                .map_err(|_| "a module holds more kernels than its exports can name".to_owned())?;
            crate::wasm_jit::install_kernel_module(&self.module, &self.cache_key, kernels)
        }

        /// Run kernel `index` on the arrays, with their tables bound. When the
        /// worker no longer holds the module, it is installed again from its
        /// bytes and the call made once more.
        ///
        /// # Panics
        ///
        /// When `index` names no kernel. The run ends with an error naming
        /// the kernels' owners when the module is still missing after it was
        /// installed again, or the worker answers a status no kernel
        /// returns.
        #[cfg(target_arch = "wasm32")]
        #[inline(always)]
        pub fn run(&self, index: usize, arrays: Arrays<'_>) -> Result<(), RunError> {
            let extents = self.extents[index];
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
            // A table of knots the kernel computes reads them from the
            // variables, as the module stores them.
            let (knots, count) = (variables.as_ptr(), variables.len());
            let call = |handle: u32| {
                frame::call(nodes, branches, parameters, variables, |frame| {
                    let call =
                        || crate::wasm_jit::dispatch_kernel_entry(handle, index as u32, frame);
                    if extents.tables {
                        crate::jit::spice::with_tables_and_variables(tables, knots, count, call)
                    } else {
                        call()
                    }
                })
            };
            call_installed(&self.handle, call, || self.install())
                .unwrap_or_else(|detail| self.fail(index, &detail))
        }

        /// End the run: kernel `index` could not be called, as `detail` says.
        #[cfg(target_arch = "wasm32")]
        #[cold]
        #[inline(never)]
        fn fail(&self, index: usize, detail: &str) -> ! {
            crate::wasm_jit::fail_kernel_call(&format!(
                "The compiled behavioural expressions of {} could not run kernel {index} of \
                 module {}: {detail}.",
                self.owners.join(", "),
                self.cache_key
            ))
        }
    }

    /// Call the module `handle` names, and what its kernel answered. When the
    /// worker holds no module for the handle, as after it evicts one,
    /// `reinstall` installs the module again and the call is made once more;
    /// a module still missing then is an error, never another attempt.
    #[cfg(any(target_arch = "wasm32", test))]
    #[inline(always)]
    fn call_installed(
        handle: &AtomicU32,
        mut call: impl FnMut(u32) -> (i32, i32),
        reinstall: impl FnOnce() -> Result<u32, String>,
    ) -> Result<Result<(), super::RunError>, String> {
        use super::RunError;
        use crate::wasm_jit::{
            WASM_JIT_STATUS_OK, WASM_JIT_STATUS_SPICE_WIDE, WASM_JIT_STATUS_UNKNOWN_KERNEL,
        };
        // One call site, so the size-optimised browser build still inlines
        // the call into the kernel's dispatch.
        let mut reinstall = Some(reinstall);
        let mut installed = handle.load(Ordering::Relaxed);
        let answered = loop {
            let answered = call(installed);
            match reinstall.take() {
                Some(reinstall) if answered.0 == WASM_JIT_STATUS_UNKNOWN_KERNEL => {
                    installed = reinstall()?;
                    handle.store(installed, Ordering::Relaxed);
                }
                _ => break answered,
            }
        };
        match answered {
            (WASM_JIT_STATUS_OK, WASM_JIT_STATUS_OK) => Ok(Ok(())),
            (WASM_JIT_STATUS_SPICE_WIDE, _) | (WASM_JIT_STATUS_OK, WASM_JIT_STATUS_SPICE_WIDE) => {
                Ok(Err(RunError::Wide))
            }
            (WASM_JIT_STATUS_UNKNOWN_KERNEL, _) => {
                Err("the browser does not hold the module it installed again for the call".into())
            }
            (status, recorded) => Err(format!(
                "the browser answered status {status}, recorded {recorded}"
            )),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::RunError;
        use super::{AtomicU32, Ordering, call_installed};
        use crate::wasm_jit::{
            WASM_JIT_STATUS_OK, WASM_JIT_STATUS_RUNTIME_ERROR, WASM_JIT_STATUS_SPICE_WIDE,
            WASM_JIT_STATUS_UNKNOWN_KERNEL,
        };

        const RAN: (i32, i32) = (WASM_JIT_STATUS_OK, WASM_JIT_STATUS_OK);
        const UNKNOWN: (i32, i32) = (WASM_JIT_STATUS_UNKNOWN_KERNEL, WASM_JIT_STATUS_OK);

        #[test]
        fn an_installed_module_is_called_once_and_never_installed_again() {
            let handle = AtomicU32::new(3);
            let mut calls = Vec::new();
            let answer = call_installed(
                &handle,
                |handle| {
                    calls.push(handle);
                    RAN
                },
                || panic!("an installed module is not installed again"),
            );
            assert_eq!(answer, Ok(Ok(())));
            assert_eq!(calls, [3]);
        }

        #[test]
        fn an_evicted_module_is_installed_again_and_called_once_more() {
            let handle = AtomicU32::new(3);
            let mut calls = Vec::new();
            let mut installs = 0;
            let answer = call_installed(
                &handle,
                |handle| {
                    calls.push(handle);
                    if handle == 3 { UNKNOWN } else { RAN }
                },
                || {
                    installs += 1;
                    Ok(8)
                },
            );
            assert_eq!(answer, Ok(Ok(())));
            assert_eq!((calls.as_slice(), installs), ([3, 8].as_slice(), 1));
            assert_eq!(
                handle.load(Ordering::Relaxed),
                8,
                "the next call names the new handle"
            );
        }

        #[test]
        fn a_module_missing_after_it_is_installed_again_is_an_error_not_a_loop() {
            let handle = AtomicU32::new(3);
            let mut calls = 0;
            let answer = call_installed(
                &handle,
                |_| {
                    calls += 1;
                    UNKNOWN
                },
                || Ok(8),
            );
            assert!(answer.unwrap_err().contains("installed again"));
            assert_eq!(calls, 2);
            let refused = call_installed(&handle, |_| UNKNOWN, || Err("no room".into()));
            assert_eq!(refused, Err("no room".into()));
        }

        #[test]
        fn statuses_no_kernel_answers_are_errors_and_wide_ones_decline() {
            let handle = AtomicU32::new(1);
            let wide = |answered| call_installed(&handle, |_| answered, || Ok(2));
            assert_eq!(
                wide((WASM_JIT_STATUS_SPICE_WIDE, WASM_JIT_STATUS_OK)),
                Ok(Err(RunError::Wide))
            );
            assert_eq!(
                wide((WASM_JIT_STATUS_OK, WASM_JIT_STATUS_SPICE_WIDE)),
                Ok(Err(RunError::Wide))
            );
            assert!(wide((WASM_JIT_STATUS_RUNTIME_ERROR, WASM_JIT_STATUS_OK)).is_err());
            assert!(wide((WASM_JIT_STATUS_OK, WASM_JIT_STATUS_RUNTIME_ERROR)).is_err());
        }
    }

    /// The frame every kernel call lends its module, kept for the thread:
    /// its operand region is the module's to write before it reads it, so
    /// a call fills in only the header.
    #[cfg(target_arch = "wasm32")]
    mod frame {
        use crate::wasm_jit::{WASM_JIT_STATUS_OK, WasmJitDispatchFrame, WasmJitEvalFrame};
        use std::cell::RefCell;

        thread_local! {
            static FRAME: RefCell<Option<Box<WasmJitDispatchFrame>>> = const { RefCell::new(None) };
        }

        /// A slice's offset and length in this module's memory, both zero
        /// when it is empty.
        fn capability(slice: &[f64]) -> (u32, u32) {
            if slice.is_empty() {
                (0, 0)
            } else {
                (slice.as_ptr() as usize as u32, slice.len() as u32)
            }
        }

        /// `dispatch` on the thread's frame, lending it the arrays; the
        /// status it answers, and the status the kernel recorded.
        #[inline(always)]
        pub(super) fn call(
            nodes: &[f64],
            branches: &[f64],
            parameters: &[f64],
            variables: &mut [f64],
            dispatch: impl FnOnce(u32) -> i32,
        ) -> (i32, i32) {
            FRAME.with(|cell| {
                let mut slot = cell.borrow_mut();
                let frame = slot.get_or_insert_with(|| {
                    Box::new(WasmJitDispatchFrame::new(WasmJitEvalFrame::default()))
                });
                let header = &mut frame.frame;
                header.error_status = WASM_JIT_STATUS_OK;
                (header.terminal_voltages_ptr, header.terminal_voltages_len) = capability(nodes);
                (header.internal_voltages_ptr, header.internal_voltages_len) = capability(branches);
                (header.parameters_ptr, header.parameters_len) = capability(parameters);
                (header.variables_ptr, header.variables_len) = capability(variables);
                let offset = header as *mut WasmJitEvalFrame as usize as u32;
                let status = dispatch(offset);
                (status, frame.frame.error_status)
            })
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
