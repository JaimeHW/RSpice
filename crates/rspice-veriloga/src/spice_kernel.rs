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
//! A kernel reads three arrays — node values, branch values and parameters —
//! and writes its outputs into a fourth. Literals a front end wants to vary
//! without recompiling are parameters; constants are folded into the code.

pub use crate::jit::spice::{ScaledOp, SpiceCall, SpiceFunction, SpiceRule, Wide, evaluate};
pub use rspice_veriloga_runtime::spice_expr::{SpiceOp, SpiceWaveform};

use crate::jit::JitError;
use crate::jit::expr::{CompareOp, NativeOp, VoltageNode};
use crate::jit::plan_program::BlockProgram;
use crate::jit::ssa::{BlockId, BuilderTerminator, BuilderValue, ProgramBuilder, ValueType};
use rustc_hash::FxHashMap;

/// An array element a kernel reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Input {
    /// A node value.
    Node(usize),
    /// A branch value.
    Branch(usize),
    /// A parameter: a pooled literal or an environment value.
    Parameter(usize),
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
    nodes: Vec<(Node, Box<[Value]>)>,
    interned: FxHashMap<(Node, Box<[Value]>), Value>,
    outputs: Vec<Option<Value>>,
}

impl KernelBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, node: Node, operands: &[Value]) -> Value {
        for operand in operands {
            assert!(
                (operand.0 as usize) < self.nodes.len(),
                "{operand:?} is not a value of this kernel"
            );
        }
        let key = (node, Box::<[Value]>::from(operands));
        if let Some(value) = self.interned.get(&key) {
            return *value;
        }
        let value =
            Value(u32::try_from(self.nodes.len()).expect("a kernel's value count fits u32"));
        self.nodes.push(key.clone());
        self.interned.insert(key, value);
        value
    }

    pub fn input(&mut self, input: Input) -> Value {
        self.push(Node::Input(input), &[])
    }

    pub fn constant(&mut self, value: f64) -> Value {
        self.push(Node::Constant(value.to_bits()), &[])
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
    /// built, then the output stores in slot order.
    pub fn finish(self) -> Result<Kernel, JitError> {
        let mut live = vec![false; self.nodes.len()];
        for value in self.outputs.iter().flatten() {
            live[value.0 as usize] = true;
        }
        for index in (0..self.nodes.len()).rev() {
            if live[index] {
                for operand in self.nodes[index].1.iter() {
                    live[operand.0 as usize] = true;
                }
            }
        }

        let mut extents = Extents::default();
        let mut builder = ProgramBuilder::new(&[Vec::new()])?;
        let block = BlockId::new(0)?;
        builder.begin_block(block)?;
        let mut built = vec![None; self.nodes.len()];
        let resolve = |built: &[Option<BuilderValue>], value: Value| {
            built[value.0 as usize].expect("an operand precedes its use")
        };
        for (index, (node, operands)) in self.nodes.iter().enumerate() {
            if !live[index] {
                continue;
            }
            let op = match *node {
                Node::Input(input) => {
                    extents.read(input);
                    match input {
                        Input::Node(index) => NativeOp::LoadVoltage {
                            pos: VoltageNode::Terminal(index),
                            neg: VoltageNode::Ground,
                        },
                        Input::Branch(index) => NativeOp::LoadVoltage {
                            pos: VoltageNode::Internal(index),
                            neg: VoltageNode::Ground,
                        },
                        Input::Parameter(index) => NativeOp::LoadParam(index),
                    }
                }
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
            };
            let operands = operands
                .iter()
                .map(|operand| resolve(&built, *operand))
                .collect::<Vec<_>>();
            built[index] = Some(builder.push(op, &operands, ValueType::F64)?);
        }
        let mut result = None;
        for (slot, value) in self.outputs.iter().enumerate() {
            let Some(value) = value else {
                continue;
            };
            extents.outputs = slot + 1;
            let source = resolve(&built, *value);
            result =
                Some(builder.push(NativeOp::StoreVariable(slot), &[source], ValueType::F64)?);
        }
        let result = match result {
            Some(result) => result,
            None => builder.push(NativeOp::Const(0.0), &[], ValueType::F64)?,
        };
        builder.end_block(BuilderTerminator::Return(result))?;
        Ok(Kernel {
            program: BlockProgram::adopt_stateless(builder.finish(block, block)?),
            extents,
        })
    }
}

/// How many elements of each array a kernel reads or writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Extents {
    nodes: usize,
    branches: usize,
    parameters: usize,
    outputs: usize,
}

impl Extents {
    fn read(&mut self, input: Input) {
        match input {
            Input::Node(index) => self.nodes = self.nodes.max(index + 1),
            Input::Branch(index) => self.branches = self.branches.max(index + 1),
            Input::Parameter(index) => self.parameters = self.parameters.max(index + 1),
        }
    }
}

/// A built kernel, ready to compile.
#[derive(Debug, Clone)]
pub struct Kernel {
    program: BlockProgram,
    extents: Extents,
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

    /// How many outputs the kernel writes.
    pub fn output_count(&self) -> usize {
        self.extents.outputs
    }

    /// How many operations the kernel performs.
    pub fn operation_count(&self) -> usize {
        self.program.ssa().instructions().len()
    }
}

#[cfg(feature = "native")]
pub use native::NativeKernels;

#[cfg(feature = "native")]
mod native {
    use super::{Extents, Kernel, Wide};
    use crate::jit::JitError;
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
        _memory: ExecutableMemory,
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
                .map(|kernel| kernel.program.ssa())
                .collect::<Vec<_>>();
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
                Ok(Self {
                    entries,
                    _memory: memory,
                })
            }
        }

        pub fn len(&self) -> usize {
            self.entries.len()
        }

        pub fn is_empty(&self) -> bool {
            self.entries.is_empty()
        }

        /// Run kernel `index` on the arrays, writing its outputs.
        ///
        /// # Panics
        ///
        /// When an array is shorter than the kernel reads or writes.
        pub fn run(
            &self,
            index: usize,
            nodes: &[f64],
            branches: &[f64],
            parameters: &[f64],
            outputs: &mut [f64],
        ) -> Result<(), Wide> {
            let (entry, extents) = self.entries[index];
            assert!(
                nodes.len() >= extents.nodes
                    && branches.len() >= extents.branches
                    && parameters.len() >= extents.parameters
                    && outputs.len() >= extents.outputs,
                "kernel {index} reads {extents:?}"
            );
            CONTEXT.with(|context| {
                let mut context = context.borrow_mut();
                context.voltages = nodes.as_ptr();
                context.internal_voltages = branches.as_ptr();
                context.params = parameters.as_ptr();
                // SAFETY: the context is bound to arrays at least as long as
                // the kernel reads, and `outputs` as long as it writes.
                unsafe { entry(&*context, outputs.as_mut_ptr()) };
                context.voltages = std::ptr::null();
                context.internal_voltages = std::ptr::null();
                context.params = std::ptr::null();
                if context.runtime_status.failed() {
                    context.runtime_status.clear();
                    Err(Wide)
                } else {
                    Ok(())
                }
            })
        }
    }
}

/// `kernels` as one WebAssembly module, the n-th kernel exported as
/// `rspice_wasm_jit_value_{n:08x}` under the JIT's frame ABI: node values as
/// terminal voltages, branch values as internal voltages, parameters, and
/// outputs as variables.
#[cfg(feature = "wasm-jit")]
pub fn wasm_module(kernels: &[&Kernel]) -> Result<Vec<u8>, crate::wasm_jit::WasmJitError> {
    let programs = kernels
        .iter()
        .map(|kernel| &kernel.program)
        .collect::<Vec<_>>();
    crate::wasm_jit::emit_spice_module(&programs)
}

#[cfg(test)]
#[path = "spice_kernel/tests.rs"]
pub(crate) mod tests;
