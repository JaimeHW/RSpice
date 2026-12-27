//! The browser backend's kernels, run on the host: the oracle's check of the
//! WebAssembly encoding without a browser.
//!
//! Each program's module executes in wasmi, an independent engine. Its
//! memory holds a copy of the running frame — the context's countdown, the
//! path from the context to the running kernel's descriptor table, that
//! table, and the kernel's cells — and its table holds, at each helper's
//! slot, a host function that calls the real helper at its native address
//! with the context's cells pointing at the engine's copy, the countdown
//! carried across. So the real driver and the real helpers run exactly as on
//! the compiled path, and only the kernel's own instructions run in the
//! engine. A kernel a helper runs while another is suspended in it (an event
//! expression) gets an instance of its own.
//!
//! Never shipped: the oracle's test configuration only.

use std::ffi::c_void;
use std::sync::Mutex;

use wasmi::{
    Caller, Engine, Func, Linker, Memory, MemoryType, Module, Nullable, Ref, Store, Table,
    TableType, TypedFunc,
};

use super::lir::Function;
use super::runtime::{self, Cell, Kernel, KernelContext, KernelFn};
use super::wasm::{CONTEXT_KERNEL, KERNEL_DESCRIPTORS, Split, TABLE_IMPORT, kernel_export};
use crate::jit::{JitError, JitResult};
use crate::wasm_jit::{WASM_JIT_IMPORT_MODULE, WASM_JIT_MEMORY_IMPORT};

/// Where the context, the running kernel and its descriptor table sit in
/// the engine's memory, each with the room the host gives it; the cells
/// follow the longest table.
const CONTEXT_AT: usize = 16;
/// Where the running frame's cells pointer is in the native context.
const CONTEXT_CELLS: usize = std::mem::offset_of!(KernelContext<'static>, cells);
const KERNEL_AT: usize = (CONTEXT_AT + size_of::<KernelContext<'static>>()).next_multiple_of(16);
const TABLE_AT: usize = (KERNEL_AT + size_of::<Kernel>()).next_multiple_of(16);

/// The native frame of the kernel an instance is running.
#[derive(Clone, Copy)]
struct Frame {
    context: *mut c_void,
    cells: *mut Cell,
    count: usize,
}

#[derive(Default)]
struct Host {
    frame: Option<Frame>,
}

struct Instance {
    store: Store<Host>,
    memory: Memory,
    kernels: Vec<TypedFunc<(i32, i32, i32), i64>>,
}

// Safety: an instance runs on the thread that took it from the pool, and the
// frame pointers it holds are only dereferenced during that thread's call.
unsafe impl Send for Instance {}

/// A program's module, compiled for the engine, with spare instances.
pub(crate) struct WasmKernels {
    engine: Engine,
    module: Module,
    /// Native helper addresses, by table slot.
    helpers: Vec<usize>,
    kernels: usize,
    /// Each kernel's descriptors' addresses, by index.
    tables: Vec<Box<[u64]>>,
    cells_at: usize,
    pool: Mutex<Vec<Instance>>,
}

/// Encode `functions` as the browser would get them, numbering each helper's
/// slot in a table of their own, and compile the module for the engine.
pub(crate) fn publish(
    functions: &[&Function],
    kernels: &[Kernel],
) -> JitResult<(Vec<KernelFn>, WasmKernels)> {
    let tables = kernels
        .iter()
        .map(|kernel| kernel.descriptor_addresses.clone())
        .collect();
    publish_with(functions, tables, Split::default())
}

/// [`publish`], with each kernel's descriptors' addresses given, and split
/// as `split` says.
fn publish_with(
    functions: &[&Function],
    tables: Vec<Box<[u64]>>,
    split: Split,
) -> JitResult<(Vec<KernelFn>, WasmKernels)> {
    let descriptors: Vec<&[u64]> = tables.iter().map(|table| &**table).collect();
    let longest = tables.iter().map(|table| table.len()).max().unwrap_or(0);
    let cells_at = (TABLE_AT + longest * 8).next_multiple_of(16);
    let mut helpers: Vec<usize> = Vec::new();
    let bytes = super::wasm::module_split(functions, &descriptors, split, |function| {
        let slot = match helpers.iter().position(|&helper| helper == function) {
            Some(slot) => slot,
            None => {
                helpers.push(function);
                helpers.len() - 1
            }
        };
        u32::try_from(slot).map_err(|_| engine_error("helper count"))
    })?;
    let engine = Engine::default();
    let module = Module::new(&engine, &bytes[..])
        .map_err(|error| engine_error(format!("the module does not validate: {error}")))?;
    Ok((
        vec![hosted as KernelFn; functions.len()],
        WasmKernels {
            engine,
            module,
            helpers,
            kernels: functions.len(),
            tables,
            cells_at,
            pool: Mutex::new(Vec::new()),
        },
    ))
}

fn engine_error(detail: impl Into<smol_str::SmolStr>) -> JitError {
    JitError::Encoding {
        model: "digital-wasm".into(),
        detail: detail.into(),
    }
}

/// Every kernel's entry: the kernel the context is running, in the engine.
///
/// # Safety
/// As calling the kernel natively.
unsafe extern "C" fn hosted(context: *mut c_void, cells: *mut Cell, entry: u32) -> u64 {
    // Safety: the driver passes its running context.
    let (program, index) = unsafe { runtime::running(context) };
    let kernels = program
        ._image
        .downcast_ref::<WasmKernels>()
        .expect("a hosted program keeps its module");
    let frame = Frame {
        context,
        cells,
        count: program.kernels[index].layout.cells as usize,
    };
    let result = kernels.run(index, frame, entry);
    #[cfg(test)]
    super::oracle::WASMI.set(super::oracle::WASMI.get() + 1);
    result
}

impl WasmKernels {
    fn instantiate(&self) -> Instance {
        let mut store = Store::new(&self.engine, Host::default());
        let memory = Memory::new(&mut store, MemoryType::new(1, None)).expect("engine memory");
        let slots = u32::try_from(self.helpers.len()).expect("helper count");
        let table = Table::new(
            &mut store,
            TableType::new(wasmi::RefType::Func, slots, None),
            Ref::Func(Nullable::Null),
        )
        .expect("engine table");
        let cells_at = self.cells_at;
        for (slot, &address) in self.helpers.iter().enumerate() {
            let helper = Func::wrap(
                &mut store,
                move |mut caller: Caller<'_, Host>, context: i32, arg: i64| -> i64 {
                    assert_eq!(context as usize, CONTEXT_AT, "a helper's context");
                    let frame = caller.data().frame.expect("a running frame");
                    let data = memory.data_mut(&mut caller);
                    let countdown = word(data, CONTEXT_AT);
                    let cells = data[cells_at..].as_mut_ptr().cast::<Cell>();
                    assert!(cells.is_aligned(), "the engine's cells are aligned");
                    // Safety: the frame is the running kernel's, whose
                    // cells, while the helper runs, are the engine's copy,
                    // which nothing else touches; and the address is one its
                    // lowering named a helper's.
                    let (status, countdown) = unsafe {
                        let native = frame.context.cast::<u8>();
                        native.cast::<u64>().write(countdown);
                        let running = native.add(CONTEXT_CELLS).cast::<*mut Cell>();
                        let own = running.replace(cells);
                        let helper = std::mem::transmute::<
                            usize,
                            unsafe extern "C" fn(*mut c_void, u64) -> u64,
                        >(address);
                        let status = helper(frame.context, arg as u64);
                        assert_eq!(running.replace(own), cells, "a helper changed frames");
                        (status, native.cast::<u64>().read())
                    };
                    memory.data_mut(&mut caller)[CONTEXT_AT..CONTEXT_AT + 8]
                        .copy_from_slice(&countdown.to_le_bytes());
                    status as i64
                },
            );
            table
                .set(&mut store, slot as u64, Ref::Func(Nullable::Val(helper)))
                .expect("engine table slot");
        }
        let mut linker = Linker::new(&self.engine);
        linker
            .define(WASM_JIT_IMPORT_MODULE, WASM_JIT_MEMORY_IMPORT, memory)
            .expect("define memory");
        linker
            .define(WASM_JIT_IMPORT_MODULE, TABLE_IMPORT, table)
            .expect("define table");
        let instance = linker
            .instantiate_and_start(&mut store, &self.module)
            .expect("instantiate the module");
        let kernels = (0..self.kernels)
            .map(|index| {
                instance
                    .get_typed_func::<(i32, i32, i32), i64>(&store, &kernel_export(index))
                    .expect("a kernel export")
            })
            .collect();
        Instance {
            store,
            memory,
            kernels,
        }
    }

    fn run(&self, index: usize, frame: Frame, entry: u32) -> u64 {
        let spare = self
            .pool
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .pop();
        let mut instance = spare.unwrap_or_else(|| self.instantiate());
        let needed = self.cells_at + frame.count * 16;
        let have = instance.memory.data(&instance.store).len();
        if needed > have {
            let pages = (needed - have).div_ceil(65536) as u64;
            instance
                .memory
                .grow(&mut instance.store, pages)
                .expect("engine memory grows");
        }
        instance.store.data_mut().frame = Some(frame);
        let memory = instance.memory.data_mut(&mut instance.store);
        // The path the kernel reads its descriptors along: context to
        // kernel, kernel to table.
        let word = |memory: &mut [u8], at: usize, value: usize| {
            memory[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
        };
        word(memory, CONTEXT_AT + CONTEXT_KERNEL as usize, KERNEL_AT);
        word(memory, KERNEL_AT + KERNEL_DESCRIPTORS as usize, TABLE_AT);
        for (at, address) in (TABLE_AT..).step_by(8).zip(&*self.tables[index]) {
            memory[at..at + 8].copy_from_slice(&address.to_le_bytes());
        }
        // Safety: the caller's frame.
        unsafe { copy_in(memory, frame, self.cells_at) };
        let status = instance.kernels[index]
            .call(
                &mut instance.store,
                (CONTEXT_AT as i32, self.cells_at as i32, entry as i32),
            )
            .unwrap_or_else(|trap| panic!("a hosted digital kernel trapped: {trap}"));
        // Safety: as above.
        unsafe { copy_out(instance.memory.data(&instance.store), frame, self.cells_at) };
        instance.store.data_mut().frame = None;
        self.pool
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(instance);
        status as u64
    }
}

/// The native frame into the engine's memory.
///
/// # Safety
/// `frame` is live.
unsafe fn copy_in(memory: &mut [u8], frame: Frame, cells_at: usize) {
    let countdown = unsafe { (frame.context as *const i64).read() };
    memory[CONTEXT_AT..CONTEXT_AT + 8].copy_from_slice(&countdown.to_le_bytes());
    let cells = unsafe { std::slice::from_raw_parts(frame.cells, frame.count) };
    for (index, cell) in cells.iter().enumerate() {
        let at = cells_at + index * 16;
        memory[at..at + 8].copy_from_slice(&cell.a.to_le_bytes());
        memory[at + 8..at + 16].copy_from_slice(&cell.b.to_le_bytes());
    }
}

/// The little-endian word at `at`.
fn word(memory: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(memory[at..at + 8].try_into().expect("eight bytes"))
}

/// The engine's memory back into the native frame.
///
/// # Safety
/// `frame` is live, and nothing else borrows it.
unsafe fn copy_out(memory: &[u8], frame: Frame, cells_at: usize) {
    let word = |at: usize| word(memory, at);
    unsafe { (frame.context as *mut i64).write(word(CONTEXT_AT) as i64) };
    let cells = unsafe { std::slice::from_raw_parts_mut(frame.cells, frame.count) };
    for (index, cell) in cells.iter_mut().enumerate() {
        let at = cells_at + index * 16;
        cell.a = word(at);
        cell.b = word(at + 8);
    }
}

/// Random LIR programs, run natively and by the engine over the WebAssembly
/// backend's module, must leave identical cells, helper journals and
/// statuses.
#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests {
    use std::ffi::c_void;

    use super::{Frame, Split, publish_with};
    use crate::jit::digital::lir::{Function, Op};
    use crate::native::aarch64::digital_emulator::tests::{
        FakeContext, Random, initial_cells, native, program,
    };

    /// `function` in the engine, split as `split` says, its calls'
    /// arguments its descriptors, as a lowered kernel's are.
    fn hosted(function: &Function, split: Split) -> (Vec<super::KernelFn>, super::WasmKernels) {
        let mut table: Vec<u64> = Vec::new();
        for op in function.blocks.iter().flat_map(|block| &block.ops) {
            if let Op::Call { arg, .. } = op
                && !table.contains(arg)
            {
                table.push(*arg);
            }
        }
        publish_with(&[function], vec![table.into_boxed_slice()], split)
            .expect("the module validates")
    }

    /// `function` with each float operation's second operand set, just
    /// before it, to a number, so no operation sees two NaNs: which one's
    /// payload the result carries WebAssembly leaves to the engine. A
    /// browser's is the processor's, as native code's is; wasmi's depends on
    /// where its operands sit.
    fn one_nan_at_most(mut function: Function, random: &mut Random) -> Function {
        for block in &mut function.blocks {
            let mut ops = Vec::with_capacity(block.ops.len());
            for op in block.ops.drain(..) {
                if let Op::Float { b, .. } = op {
                    let value = match random.below(4) {
                        0 => 0.0,
                        1 => f64::INFINITY,
                        _ => random.next() as f64 / 7.0,
                    };
                    ops.push(Op::Imm {
                        dst: b,
                        value: value.to_bits(),
                    });
                }
                ops.push(op);
            }
            block.ops = ops;
        }
        function
    }

    /// Every program whole, and split into regions of one block, where
    /// every jump leaves its region, and of three. The helpers read and
    /// write the frame's cells, as the real ones do.
    #[test]
    fn digital_wasm_engine_agrees_with_native_code_on_random_programs() {
        assert_eq!(
            std::mem::offset_of!(FakeContext, cells),
            super::CONTEXT_CELLS,
            "the test context's cells where the real context's are"
        );
        let mut random = Random(0x0057_A5A1);
        let mut runs = 0;
        for round in 0..900 {
            let split = [Split::default(), Split::Blocks(1), Split::Blocks(3)][round % 3];
            let function = one_nan_at_most(program(&mut random), &mut random);
            let (_code, entry) = native(&function);
            let (_, hosted) = hosted(&function, split);
            let cells = initial_cells(&mut random);
            let countdown = 1 + random.below(4) as i64;
            for index in 0..function.entries.len() as u32 {
                let mut x64_cells = cells.clone();
                let mut x64_context = FakeContext::new(countdown, &mut x64_cells);
                let x64 = unsafe {
                    entry(
                        &mut x64_context as *mut FakeContext as *mut c_void,
                        x64_cells.as_mut_ptr(),
                        index,
                    )
                };
                let mut wasm_cells = cells.clone();
                let mut wasm_context = FakeContext::new(countdown, &mut wasm_cells);
                let wasm = hosted.run(
                    0,
                    Frame {
                        context: &mut wasm_context as *mut FakeContext as *mut c_void,
                        cells: wasm_cells.as_mut_ptr(),
                        count: wasm_cells.len(),
                    },
                    index,
                );
                assert_eq!(
                    wasm, x64,
                    "status of entry {index} of {function:#?}, {split:?}"
                );
                assert_eq!(
                    wasm_context.observed(),
                    x64_context.observed(),
                    "context of entry {index} of {function:#?}, {split:?}"
                );
                assert_eq!(
                    wasm_context.cells,
                    wasm_cells.as_ptr() as usize,
                    "the context's own cells, after"
                );
                assert!(
                    wasm_cells == x64_cells,
                    "cells of entry {index} of {function:#?}, {split:?}"
                );
                runs += 1;
            }
        }
        eprintln!("{runs} random kernel runs agree");
    }

    /// A kernel whose dispatch is longer than one `br_table` holds: a loop
    /// back across chunks, and entries in every chunk. Whole; in two regions,
    /// each a dispatch of two chunks, the loop back leaving the second for
    /// the first; and in regions of at most 64 KiB, as a kernel past an
    /// engine's function size is.
    #[test]
    fn digital_wasm_engine_dispatches_a_kernel_longer_than_one_table() {
        use crate::jit::digital::lir::{BinOp, Block, CmpOp, Half, Reg, Terminator};
        const BLOCKS: u32 = 40_000;
        // State lives in cells, as the lowering keeps it, so every entry
        // starts well defined: cell 0 counts passes, cell 1 sums. Block 0
        // counts a pass; each later block adds its index to the sum, and
        // every 1000th records it; the last loops back to block 1 for three
        // passes, then the sum is the status.
        let load = |dst, cell| Op::Load {
            dst,
            cell,
            half: Half::A,
        };
        let store = |cell, src| Op::Store {
            cell,
            half: Half::A,
            src,
        };
        let imm = |dst, value| Op::Imm { dst, value };
        let add = |dst, b| Op::Bin {
            op: BinOp::Add,
            dst,
            a: dst,
            b,
        };
        let mut blocks = vec![Block {
            ops: vec![
                load(Reg::T1, 0),
                imm(Reg::T3, 1),
                add(Reg::T1, Reg::T3),
                store(0, Reg::T1),
            ],
            terminator: Terminator::Jump(1),
        }];
        for index in 1..BLOCKS - 1 {
            let mut ops = vec![
                load(Reg::T2, 1),
                imm(Reg::T3, u64::from(index)),
                add(Reg::T2, Reg::T3),
                store(1, Reg::T2),
            ];
            if index % 1000 == 0 {
                ops.push(store(2 + index / 1000, Reg::T2));
            }
            blocks.push(Block {
                ops,
                terminator: Terminator::Jump(index + 1),
            });
        }
        blocks.push(Block {
            ops: vec![
                load(Reg::T1, 0),
                imm(Reg::T3, 3),
                Op::Cmp {
                    op: CmpOp::LtU,
                    dst: Reg::T4,
                    a: Reg::T1,
                    b: Reg::T3,
                },
                imm(Reg::T3, 1),
                add(Reg::T1, Reg::T3),
                store(0, Reg::T1),
            ],
            terminator: Terminator::Branch {
                cond: Reg::T4,
                nonzero: 1,
                zero: BLOCKS,
            },
        });
        blocks.push(Block {
            ops: vec![load(Reg::T0, 1)],
            terminator: Terminator::ExitT0,
        });
        let function = Function {
            blocks,
            entries: vec![0, 17_000, 33_000, BLOCKS - 1, BLOCKS],
        };
        let (_code, entry) = native(&function);
        for split in [
            Split::default(),
            Split::Blocks(BLOCKS / 2),
            Split::Bytes(1 << 16),
        ] {
            let (_, hosted) = hosted(&function, split);
            for index in 0..function.entries.len() as u32 {
                run_both(entry, &hosted, index, split);
            }
        }
    }

    /// Entry `index` of a kernel natively and in the engine, from zeroed
    /// cells.
    fn run_both(
        entry: crate::jit::digital::runtime::KernelFn,
        hosted: &super::WasmKernels,
        index: u32,
        split: Split,
    ) {
        {
            let mut x64_cells = vec![crate::jit::digital::runtime::Cell { a: 0, b: 0 }; 64];
            let mut wasm_cells = x64_cells.clone();
            let mut x64_context = FakeContext::default();
            let mut wasm_context = FakeContext::default();
            let x64 = unsafe {
                entry(
                    &mut x64_context as *mut FakeContext as *mut c_void,
                    x64_cells.as_mut_ptr(),
                    index,
                )
            };
            let wasm = hosted.run(
                0,
                Frame {
                    context: &mut wasm_context as *mut FakeContext as *mut c_void,
                    cells: wasm_cells.as_mut_ptr(),
                    count: wasm_cells.len(),
                },
                index,
            );
            assert_eq!(wasm, x64, "status of entry {index}, {split:?}");
            assert!(wasm_cells == x64_cells, "cells of entry {index}, {split:?}");
        }
    }

    #[test]
    #[should_panic(expected = "trapped")]
    fn digital_wasm_engine_traps_an_entry_past_the_table() {
        trap_an_entry_past_the_table(Split::default());
    }

    #[test]
    #[should_panic(expected = "trapped")]
    fn digital_wasm_engine_traps_an_entry_past_a_split_kernels_table() {
        trap_an_entry_past_the_table(Split::Blocks(1));
    }

    fn trap_an_entry_past_the_table(split: Split) {
        use crate::jit::digital::lir::{Block, Terminator};
        let function = Function {
            blocks: vec![
                Block {
                    ops: vec![],
                    terminator: Terminator::Jump(1),
                },
                Block {
                    ops: vec![],
                    terminator: Terminator::Exit(0),
                },
            ],
            entries: vec![0],
        };
        let (_, hosted) = hosted(&function, split);
        let mut context = FakeContext::default();
        hosted.run(
            0,
            Frame {
                context: &mut context as *mut FakeContext as *mut c_void,
                cells: std::ptr::NonNull::dangling().as_ptr(),
                count: 0,
            },
            1,
        );
    }
}
