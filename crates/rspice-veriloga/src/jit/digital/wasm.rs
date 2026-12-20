//! The WebAssembly encoding of compiled digital kernels, for the browser.
//!
//! A translation of the LIR, instruction for instruction, as the machine
//! backends are: every semantic decision was made by the lowering. One
//! module holds a program's kernels, kernel `n` exported as
//! `rspice_wasm_jit_digital_{n:08x}` with the signature the driver calls,
//! `(context: i32, cells: i32, entry: i32) -> i64`. The module imports the
//! worker module's memory, where the context and the cells are, and its
//! function table, where the worker installs the kernels and where every
//! helper already is: a call site is a `call_indirect` of `(i32, i64) ->
//! i64` on the helper's own slot, which a function pointer is on
//! WebAssembly.
//!
//! A helper's argument is the address of its descriptor, which differs at
//! every compile; a module holding it would differ too, and the worker would
//! install every compile of a plan anew. So a call site reads its argument
//! through the running context, from the running kernel's table of its
//! descriptors' addresses, by the descriptor's index, and the module holds
//! nothing but the plan.
//!
//! The six temporaries are `i64` locals. WebAssembly has no `goto`, and a
//! kernel's control flow is any graph with an entry at every resume point,
//! so a kernel is one loop around a nest of blocks, one per LIR block,
//! innermost first:
//!
//! ```text
//! pc = n + entry                 ; entry checked against the entry count
//! loop $dispatch
//!   block $b(n-1) ... block $b0 block $trap
//!     br_table pc: $b0..$b(n-1), then $b(entries[e]) for each entry e; else $trap
//!   end unreachable
//!   end <block 0>
//!   end <block 1> ...
//! end unreachable
//! ```
//!
//! Each block's code follows the end of its own label, so a jump to the next
//! block falls through, a jump forward is one `br` out to the target's label,
//! and a jump back sets `pc` and goes round the dispatch once.
//!
//! Engines bound a `br_table` (V8 at 65,520 targets), and a kernel has no
//! bound on its blocks, so a dispatch longer than [`DISPATCH_CHUNK`] targets
//! is two: a `br_table` on `pc`'s high bits selects a chunk, and the chunk's
//! own `br_table` on its low bits selects the block. Every chunk's code sits
//! inside every block's label, so each reaches any block directly.
//!
//! Engines bound a function's size too ([`MAX_FUNCTION_BODY`]), and a kernel
//! has no bound on its code, so a kernel longer than that is split into
//! regions of consecutive blocks, a function each, laid out as above but
//! entered at one of its blocks; the kernel's export is a driver that maps the
//! entry to its block and calls the region holding it. Each block outside a
//! region that the region jumps to has a label after the region's own, whose
//! code leaves the temporaries and the target in module globals and returns;
//! the driver calls the target's region, which takes the temporaries back.

use std::borrow::Cow;

use wasm_encoder::{
    BlockType, CodeSection, ConstExpr, ExportKind, ExportSection, Function as WasmFunction,
    FunctionSection, GlobalSection, GlobalType, ImportSection, Instruction, MemArg, MemoryType,
    Module, RefType, TableType, TypeSection, ValType,
};

use super::lir::{
    BinOp, CmpOp, FloatCmp, FloatOp, Function, Label, Op, Reg, ShiftOp, Terminator, cell_offset,
};
use crate::jit::{JitError, JitResult};
use crate::wasm_jit::{WASM_JIT_IMPORT_MODULE, WASM_JIT_MEMORY_IMPORT};

/// The worker module's function table, as a digital module imports it.
pub(crate) const TABLE_IMPORT: &str = "table";

/// The most targets one dispatch `br_table` holds: a power of two well
/// inside every engine's bound.
const DISPATCH_CHUNK: u32 = 1 << 14;

/// The longest function body an engine compiles: the bound the WebAssembly
/// JavaScript interface sets, and V8 enforces.
pub(crate) const MAX_FUNCTION_BODY: usize = 7_654_321;

/// A leave of a region: the six temporaries to their globals, the target to
/// `NEXT`, and a return, at most.
const LEAVE_BYTES: usize = 6 * 4 + 6 + 2 + 2 + 1;
/// What a block's code in a region adds to its code in its kernel's one
/// function, at most: its label, its dispatch target and its share of a
/// chunk's dispatch; and for each of its terminator's two targets, a longer
/// branch, and the label and leave of a target outside the region.
const REGION_BLOCK_COST: usize = 2 + 5 + 1 + 2 * (5 + 3 + LEAVE_BYTES);
/// A region's prologue, loop and epilogue, at most.
const REGION_FIXED_COST: usize = 256;

/// The temporaries, `T0..T5`.
const TEMP_COUNT: u32 = 6;
/// A split kernel's module globals: the block a region leaves for, or -1,
/// and the temporaries as it leaves them.
const NEXT: u32 = 0;
const fn temp_global(temp: u32) -> u32 {
    1 + temp
}

/// Where the running kernel is in the context, and its descriptor table in
/// the kernel: the path a call site reads its argument along.
pub(crate) const CONTEXT_KERNEL: u64 =
    std::mem::offset_of!(super::runtime::KernelContext<'static>, kernel) as u64;
pub(crate) const KERNEL_DESCRIPTORS: u64 =
    std::mem::offset_of!(super::runtime::Kernel, descriptor_table) as u64;

/// The export name of kernel `index`.
pub(crate) fn kernel_export(index: usize) -> String {
    format!("rspice_wasm_jit_digital_{index:08x}")
}

/// `helper(context, arg) -> status`.
const HELPER_TYPE: u32 = 0;
/// `kernel(context, cells, entry) -> status`.
const KERNEL_TYPE: u32 = 1;

const CONTEXT: u32 = 0;
const CELLS: u32 = 1;
const ENTRY: u32 = 2;
/// The block the dispatch enters: a block, or `blocks + entry`.
const PC: u32 = 3;
/// T0..T5.
const TEMPS: u32 = 4;
/// The countdown as a poll leaves it.
const SCRATCH: u32 = 10;

const fn local(temp: Reg) -> u32 {
    TEMPS + temp as u32
}

fn encoding(detail: impl Into<smol_str::SmolStr>) -> JitError {
    JitError::Encoding {
        model: "digital-wasm".into(),
        detail: detail.into(),
    }
}

/// `functions` as one module, kernel `n` the `n`-th. `slot` names the
/// function-table slot of the helper at a call site's address.
#[cfg(target_arch = "wasm32")]
pub(crate) fn module(
    functions: &[&Function],
    descriptors: &[&[u64]],
    slot: impl FnMut(usize) -> JitResult<u32>,
) -> JitResult<Vec<u8>> {
    module_split(functions, descriptors, Split::default(), slot)
}

/// How kernels are split into regions.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Split {
    /// A kernel longer than this many bytes, into regions of at most that.
    Bytes(usize),
    /// Every kernel, into regions of this many blocks.
    #[cfg(test)]
    Blocks(u32),
}

impl Default for Split {
    fn default() -> Self {
        Self::Bytes(MAX_FUNCTION_BODY)
    }
}

impl Split {
    /// The longest function it leaves.
    fn limit(self) -> usize {
        match self {
            Self::Bytes(limit) => limit,
            #[cfg(test)]
            Self::Blocks(_) => MAX_FUNCTION_BODY,
        }
    }
}

/// [`module`], its kernels split as `split` says.
pub(crate) fn module_split(
    functions: &[&Function],
    descriptors: &[&[u64]],
    split: Split,
    mut slot: impl FnMut(usize) -> JitResult<u32>,
) -> JitResult<Vec<u8>> {
    if descriptors.len() != functions.len() {
        return Err(encoding("a kernel without its descriptors"));
    }
    // Each kernel's function, then the regions of those split.
    let mut kernels = Vec::with_capacity(functions.len());
    let mut regions = Vec::new();
    let first_region = u32::try_from(functions.len()).map_err(|_| encoding("kernel count"))?;
    for (function, descriptors) in functions.iter().zip(descriptors) {
        let mut indices = std::collections::HashMap::with_capacity(descriptors.len());
        for (index, address) in (0u32..).zip(*descriptors) {
            indices.entry(*address).or_insert(index);
        }
        let (whole, sizes) = body(function, &indices, &mut slot, Span::Whole)?;
        let spans = match split {
            Split::Bytes(limit) if whole.byte_len() <= limit => {
                kernels.push(whole);
                continue;
            }
            Split::Bytes(limit) => partition(&sizes, limit)?,
            #[cfg(test)]
            Split::Blocks(count) => {
                let blocks = sizes.len() as u32;
                (0..blocks)
                    .step_by(count.max(1) as usize)
                    .map(|start| start..blocks.min(start + count.max(1)))
                    .collect()
            }
        };
        let base = u32::try_from(regions.len())
            .ok()
            .and_then(|count| first_region.checked_add(count))
            .ok_or_else(|| encoding("function count"))?;
        kernels.push(driver(function, &spans, base)?);
        for span in spans {
            regions.push(body(function, &indices, &mut slot, Span::Region(span))?.0);
        }
    }
    let limit = split.limit();
    if let Some(size) = kernels
        .iter()
        .chain(&regions)
        .map(WasmFunction::byte_len)
        .find(|&size| size > limit)
    {
        return Err(encoding(format!(
            "a function is {size} bytes, past the {limit} bytes an engine compiles"
        )));
    }

    let mut module = Module::new();
    let mut types = TypeSection::new();
    types
        .ty()
        .function([ValType::I32, ValType::I64], [ValType::I64]);
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I64]);
    module.section(&types);

    let mut imports = ImportSection::new();
    imports.import(
        WASM_JIT_IMPORT_MODULE,
        WASM_JIT_MEMORY_IMPORT,
        MemoryType {
            minimum: 0,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        },
    );
    imports.import(
        WASM_JIT_IMPORT_MODULE,
        TABLE_IMPORT,
        TableType {
            element_type: RefType::FUNCREF,
            table64: false,
            minimum: 0,
            maximum: None,
            shared: false,
        },
    );
    module.section(&imports);

    let mut declared = FunctionSection::new();
    for _ in kernels.iter().chain(&regions) {
        declared.function(KERNEL_TYPE);
    }
    module.section(&declared);

    if !regions.is_empty() {
        let mut globals = GlobalSection::new();
        let global = |val_type| GlobalType {
            val_type,
            mutable: true,
            shared: false,
        };
        globals.global(global(ValType::I32), &ConstExpr::i32_const(-1));
        for _ in 0..TEMP_COUNT {
            globals.global(global(ValType::I64), &ConstExpr::i64_const(0));
        }
        module.section(&globals);
    }

    let mut exports = ExportSection::new();
    for index in 0..functions.len() {
        let function = u32::try_from(index).map_err(|_| encoding("kernel count"))?;
        exports.export(&kernel_export(index), ExportKind::Func, function);
    }
    module.section(&exports);

    let mut code = CodeSection::new();
    for function in kernels.iter().chain(&regions) {
        code.function(function);
    }
    module.section(&code);
    Ok(module.finish())
}

/// Which of a kernel's blocks a function holds.
enum Span {
    /// All of them, entered at an entry: the kernel's own function.
    Whole,
    /// Those in the range, entered at one of them, as the driver of a split
    /// kernel calls it.
    Region(std::ops::Range<u32>),
}

/// The function holding `span` of `function`'s blocks, and each block's
/// code size in it.
fn body(
    function: &Function,
    descriptors: &std::collections::HashMap<u64, u32>,
    slot: &mut impl FnMut(usize) -> JitResult<u32>,
    span: Span,
) -> JitResult<(WasmFunction, Vec<usize>)> {
    let blocks = u32::try_from(function.blocks.len()).map_err(|_| encoding("block count"))?;
    let entries = u32::try_from(function.entries.len()).map_err(|_| encoding("entry count"))?;
    if blocks
        .checked_add(entries)
        .is_none_or(|count| count > i32::MAX as u32)
    {
        return Err(encoding("dispatch table size"));
    }
    let (range, region) = match span {
        Span::Whole => (0..blocks, false),
        Span::Region(range) => (range, true),
    };
    if range.start > range.end || range.end > blocks {
        return Err(encoding("a region names no blocks"));
    }
    let count = range.end - range.start;
    // The blocks outside the region it jumps to, each a label after its own.
    let mut outside = std::collections::BTreeMap::new();
    for block in &function.blocks[range.start as usize..range.end as usize] {
        let targets = match block.terminator {
            Terminator::Jump(target) => [Some(target), None],
            Terminator::Branch { nonzero, zero, .. } => [Some(nonzero), Some(zero)],
            Terminator::Exit(_) | Terminator::ExitT0 => [None, None],
        };
        for target in targets.into_iter().flatten() {
            if !range.contains(&target) && target < blocks {
                outside.insert(target, 0);
            }
        }
    }
    for (label, local) in (count..).zip(outside.values_mut()) {
        *local = label;
    }
    let labels = count + u32::try_from(outside.len()).map_err(|_| encoding("region size"))?;
    let mut asm = Asm {
        body: WasmFunction::new([(1, ValType::I32), (7, ValType::I64)]),
        blocks,
        start: range.start,
        labels,
        outside: &outside,
        slot,
        descriptors,
    };
    // The block each value of `pc` goes to, counted from the first held.
    let mut dispatch = (0..count).collect::<Vec<u32>>();
    if region {
        // pc = the block the driver gives; the temporaries as the region
        // that left for it left them.
        asm.emit(Instruction::LocalGet(ENTRY));
        asm.emit(Instruction::LocalSet(PC));
        for temp in 0..TEMP_COUNT {
            asm.emit(Instruction::GlobalGet(temp_global(temp)));
            asm.emit(Instruction::LocalSet(TEMPS + temp));
        }
    } else {
        // if entry >= entries: trap. pc = blocks + entry.
        asm.emit(Instruction::LocalGet(ENTRY));
        asm.emit(Instruction::I32Const(entries as i32));
        asm.emit(Instruction::I32GeU);
        asm.emit(Instruction::If(BlockType::Empty));
        asm.emit(Instruction::Unreachable);
        asm.emit(Instruction::End);
        asm.emit(Instruction::LocalGet(ENTRY));
        asm.emit(Instruction::I32Const(blocks as i32));
        asm.emit(Instruction::I32Add);
        asm.emit(Instruction::LocalSet(PC));
        for entry in &function.entries {
            if *entry >= blocks {
                return Err(encoding("an entry names no block"));
            }
            dispatch.push(*entry);
        }
    }

    asm.emit(Instruction::Loop(BlockType::Empty));
    for _ in 0..=labels {
        asm.emit(Instruction::Block(BlockType::Empty));
    }
    if dispatch.len() <= DISPATCH_CHUNK as usize {
        // From inside $trap, label $b(j) is j + 1 out.
        let targets = dispatch.iter().map(|block| block + 1).collect();
        asm.emit(Instruction::LocalGet(PC));
        asm.emit(Instruction::BrTable(Cow::Owned(targets), 0));
    } else {
        // Inside $trap, one label per chunk, the first innermost.
        let chunks = dispatch.len().div_ceil(DISPATCH_CHUNK as usize) as u32;
        for _ in 0..chunks {
            asm.emit(Instruction::Block(BlockType::Empty));
        }
        asm.emit(Instruction::LocalGet(PC));
        asm.emit(Instruction::I32Const(DISPATCH_CHUNK.trailing_zeros() as i32));
        asm.emit(Instruction::I32ShrU);
        asm.emit(Instruction::BrTable(
            Cow::Owned((0..chunks).collect()),
            chunks,
        ));
        for (chunk, part) in (0..).zip(dispatch.chunks(DISPATCH_CHUNK as usize)) {
            asm.emit(Instruction::End);
            // The later chunks' labels are still open: $trap is past them,
            // and $b(j) j + 1 further.
            let trap = chunks - 1 - chunk;
            asm.emit(Instruction::LocalGet(PC));
            asm.emit(Instruction::I32Const((DISPATCH_CHUNK - 1) as i32));
            asm.emit(Instruction::I32And);
            let targets = part.iter().map(|block| trap + 1 + block).collect();
            asm.emit(Instruction::BrTable(Cow::Owned(targets), trap));
        }
    }
    asm.emit(Instruction::End);
    asm.emit(Instruction::Unreachable);

    let mut sizes = Vec::with_capacity(count as usize);
    for index in range.clone() {
        let block = &function.blocks[index as usize];
        let before = asm.body.byte_len();
        asm.emit(Instruction::End);
        for op in &block.ops {
            asm.op(op)?;
        }
        match block.terminator {
            Terminator::Jump(target) => asm.jump(index, target, 0)?,
            Terminator::Branch {
                cond,
                nonzero,
                zero,
            } => {
                asm.emit(Instruction::LocalGet(local(cond)));
                asm.emit(Instruction::I64Eqz);
                asm.emit(Instruction::I32Eqz);
                asm.check(nonzero)?;
                let (from, to) = (index - range.start, asm.label(nonzero));
                if to > from {
                    asm.emit(Instruction::BrIf(to - from - 1));
                } else {
                    asm.emit(Instruction::If(BlockType::Empty));
                    asm.jump(index, nonzero, 1)?;
                    asm.emit(Instruction::End);
                }
                asm.jump(index, zero, 0)?;
            }
            Terminator::Exit(status) => {
                asm.emit(Instruction::I64Const(status as i64));
                asm.emit(Instruction::Return);
            }
            Terminator::ExitT0 => {
                asm.emit(Instruction::LocalGet(local(Reg::T0)));
                asm.emit(Instruction::Return);
            }
        }
        sizes.push(asm.body.byte_len() - before);
    }
    for &target in outside.keys() {
        asm.emit(Instruction::End);
        asm.leave(target);
    }
    asm.emit(Instruction::End);
    asm.emit(Instruction::Unreachable);
    asm.emit(Instruction::End);
    Ok((asm.body, sizes))
}

/// Consecutive blocks into regions of at most `limit` bytes each, from each
/// block's code size in its kernel's one function. A region's code for a
/// block is never longer than that, but for [`REGION_BLOCK_COST`].
fn partition(sizes: &[usize], limit: usize) -> JitResult<Vec<std::ops::Range<u32>>> {
    let budget = limit.saturating_sub(REGION_FIXED_COST);
    let mut spans = Vec::new();
    let (mut start, mut used) = (0u32, 0usize);
    for (index, size) in (0u32..).zip(sizes) {
        let cost = size + REGION_BLOCK_COST;
        if cost > budget {
            return Err(encoding(format!(
                "a block is {size} bytes, past the {limit} bytes an engine compiles"
            )));
        }
        if used + cost > budget {
            spans.push(start..index);
            (start, used) = (index, 0);
        }
        used += cost;
    }
    let end = u32::try_from(sizes.len()).map_err(|_| encoding("block count"))?;
    spans.push(start..end);
    Ok(spans)
}

/// A split kernel's export: the entry to its block, then the block's region,
/// until a region returns without leaving for another.
fn driver(
    function: &Function,
    spans: &[std::ops::Range<u32>],
    base: u32,
) -> JitResult<WasmFunction> {
    const BLOCK: u32 = 3;
    const STATUS: u32 = 4;
    let blocks = u32::try_from(function.blocks.len()).map_err(|_| encoding("block count"))?;
    let entries = u32::try_from(function.entries.len()).map_err(|_| encoding("entry count"))?;
    let regions = u32::try_from(spans.len()).map_err(|_| encoding("region count"))?;
    if regions == 0 {
        return Err(encoding("a split kernel without regions"));
    }
    let mut body = WasmFunction::new([(1, ValType::I32), (1, ValType::I64)]);
    let mut emit = |instruction: Instruction<'_>| {
        body.instruction(&instruction);
    };
    // if entry >= entries: trap. block = entries[entry].
    emit(Instruction::LocalGet(ENTRY));
    emit(Instruction::I32Const(entries as i32));
    emit(Instruction::I32GeU);
    emit(Instruction::If(BlockType::Empty));
    emit(Instruction::Unreachable);
    emit(Instruction::End);
    emit(Instruction::Block(BlockType::Empty));
    for _ in 0..entries {
        emit(Instruction::Block(BlockType::Empty));
    }
    emit(Instruction::LocalGet(ENTRY));
    emit(Instruction::BrTable(Cow::Owned((0..entries).collect()), 0));
    for (entry, target) in (0u32..).zip(&function.entries) {
        if *target >= blocks {
            return Err(encoding("an entry names no block"));
        }
        emit(Instruction::End);
        emit(Instruction::I32Const(*target as i32));
        emit(Instruction::LocalSet(BLOCK));
        emit(Instruction::Br(entries - 1 - entry));
    }
    emit(Instruction::End);

    // loop: call the region holding `block`; return its status unless it
    // left for another block.
    emit(Instruction::Loop(BlockType::Empty));
    for _ in 0..regions {
        emit(Instruction::Block(BlockType::Empty));
    }
    for (region, next) in (0u32..).zip(spans.iter().skip(1)) {
        emit(Instruction::LocalGet(BLOCK));
        emit(Instruction::I32Const(next.start as i32));
        emit(Instruction::I32LtU);
        emit(Instruction::BrIf(region));
    }
    emit(Instruction::Br(regions - 1));
    for (region, span) in (0u32..).zip(spans) {
        emit(Instruction::End);
        emit(Instruction::LocalGet(CONTEXT));
        emit(Instruction::LocalGet(CELLS));
        emit(Instruction::LocalGet(BLOCK));
        emit(Instruction::I32Const(span.start as i32));
        emit(Instruction::I32Sub);
        emit(Instruction::Call(base + region));
        emit(Instruction::LocalSet(STATUS));
        emit(Instruction::GlobalGet(NEXT));
        emit(Instruction::LocalTee(BLOCK));
        emit(Instruction::I32Const(-1));
        emit(Instruction::I32Eq);
        emit(Instruction::If(BlockType::Empty));
        emit(Instruction::LocalGet(STATUS));
        emit(Instruction::Return);
        emit(Instruction::End);
        emit(Instruction::I32Const(-1));
        emit(Instruction::GlobalSet(NEXT));
        emit(Instruction::Br(regions - 1 - region));
    }
    emit(Instruction::End);
    emit(Instruction::Unreachable);
    emit(Instruction::End);
    Ok(body)
}

/// What a helper is passed beside the context.
#[derive(Clone, Copy)]
enum Argument {
    /// A value of the code: the poll helper's block.
    Immediate(u64),
    /// A descriptor's address, which a module never holds.
    Descriptor(u64),
}

struct Asm<'s, S> {
    body: WasmFunction,
    /// The kernel's blocks.
    blocks: u32,
    /// The first block this function holds.
    start: u32,
    /// Its labels: one per block it holds, then one per block outside it
    /// that it jumps to.
    labels: u32,
    /// The label of each block outside it that it jumps to.
    outside: &'s std::collections::BTreeMap<u32, u32>,
    slot: &'s mut S,
    /// The kernel's descriptors' indices, by address.
    descriptors: &'s std::collections::HashMap<u64, u32>,
}

/// A cell's plane, as a memory operand off the cells' base.
fn cell(cell: u32, half: super::lir::Half) -> MemArg {
    MemArg {
        offset: u64::from(cell_offset(cell, half)),
        align: 3,
        memory_index: 0,
    }
}

const COUNTDOWN: MemArg = MemArg {
    offset: 0,
    align: 3,
    memory_index: 0,
};

impl<S: FnMut(usize) -> JitResult<u32>> Asm<'_, S> {
    fn emit(&mut self, instruction: Instruction<'_>) {
        self.body.instruction(&instruction);
    }

    fn check(&self, target: Label) -> JitResult<()> {
        if target < self.blocks {
            Ok(())
        } else {
            Err(encoding("a branch names no block"))
        }
    }

    /// The label block `block` is reached at: its own, or its leave's.
    fn label(&self, block: Label) -> u32 {
        match self.outside.get(&block) {
            Some(&label) => label,
            None => block - self.start,
        }
    }

    /// From the code of block `from`, under `nested` structured labels of
    /// its own, go to block `to`.
    fn jump(&mut self, from: u32, to: Label, nested: u32) -> JitResult<()> {
        self.check(to)?;
        let (from, to) = (from - self.start, self.label(to));
        if to == from + 1 && nested == 0 {
            // Its code is next.
        } else if to > from {
            self.emit(Instruction::Br(to - from - 1 + nested));
        } else {
            self.emit(Instruction::I32Const(to as i32));
            self.emit(Instruction::LocalSet(PC));
            self.emit(Instruction::Br(self.labels - 1 - from + nested));
        }
        Ok(())
    }

    /// Leave this region for block `to`, in another.
    fn leave(&mut self, to: Label) {
        for temp in 0..TEMP_COUNT {
            self.emit(Instruction::LocalGet(TEMPS + temp));
            self.emit(Instruction::GlobalSet(temp_global(temp)));
        }
        self.emit(Instruction::I32Const(to as i32));
        self.emit(Instruction::GlobalSet(NEXT));
        self.emit(Instruction::I64Const(0));
        self.emit(Instruction::Return);
    }

    /// `T0 = function(context, argument)`.
    fn call(&mut self, function: usize, argument: Argument) -> JitResult<()> {
        let slot = (self.slot)(function)?;
        self.emit(Instruction::LocalGet(CONTEXT));
        match argument {
            Argument::Immediate(value) => self.emit(Instruction::I64Const(value as i64)),
            Argument::Descriptor(address) => {
                // context.kernel.descriptor_table[index]
                let index = *self
                    .descriptors
                    .get(&address)
                    .ok_or_else(|| encoding("a call names no descriptor of its kernel"))?;
                let pointer = |offset| MemArg {
                    offset,
                    align: 2,
                    memory_index: 0,
                };
                self.emit(Instruction::LocalGet(CONTEXT));
                self.emit(Instruction::I32Load(pointer(CONTEXT_KERNEL)));
                self.emit(Instruction::I32Load(pointer(KERNEL_DESCRIPTORS)));
                self.emit(Instruction::I64Load(MemArg {
                    offset: u64::from(index) * 8,
                    align: 3,
                    memory_index: 0,
                }));
            }
        }
        self.emit(Instruction::I32Const(slot as i32));
        self.emit(Instruction::CallIndirect {
            type_index: HELPER_TYPE,
            table_index: 0,
        });
        self.emit(Instruction::LocalSet(local(Reg::T0)));
        Ok(())
    }

    /// Return `T0` when it is not zero.
    fn exit_if_nonzero(&mut self) {
        self.emit(Instruction::LocalGet(local(Reg::T0)));
        self.emit(Instruction::I64Eqz);
        self.emit(Instruction::I32Eqz);
        self.emit(Instruction::If(BlockType::Empty));
        self.emit(Instruction::LocalGet(local(Reg::T0)));
        self.emit(Instruction::Return);
        self.emit(Instruction::End);
    }

    fn binary(&mut self, dst: Reg, a: Reg, b: Reg, op: Instruction<'_>) {
        self.emit(Instruction::LocalGet(local(a)));
        self.emit(Instruction::LocalGet(local(b)));
        self.emit(op);
        self.emit(Instruction::LocalSet(local(dst)));
    }

    fn op(&mut self, op: &Op) -> JitResult<()> {
        match *op {
            Op::Load {
                dst,
                cell: index,
                half,
            } => {
                self.emit(Instruction::LocalGet(CELLS));
                self.emit(Instruction::I64Load(cell(index, half)));
                self.emit(Instruction::LocalSet(local(dst)));
            }
            Op::Store {
                cell: index,
                half,
                src,
            } => {
                self.emit(Instruction::LocalGet(CELLS));
                self.emit(Instruction::LocalGet(local(src)));
                self.emit(Instruction::I64Store(cell(index, half)));
            }
            Op::Imm { dst, value } => {
                self.emit(Instruction::I64Const(value as i64));
                self.emit(Instruction::LocalSet(local(dst)));
            }
            Op::Mov { dst, src } => {
                self.emit(Instruction::LocalGet(local(src)));
                self.emit(Instruction::LocalSet(local(dst)));
            }
            Op::Bin { op, dst, a, b } => {
                let op = match op {
                    BinOp::Add => Instruction::I64Add,
                    BinOp::Sub => Instruction::I64Sub,
                    BinOp::Mul => Instruction::I64Mul,
                    BinOp::And => Instruction::I64And,
                    BinOp::Or => Instruction::I64Or,
                    BinOp::Xor => Instruction::I64Xor,
                };
                self.binary(dst, a, b, op);
            }
            Op::Not { dst, a } => {
                self.emit(Instruction::LocalGet(local(a)));
                self.emit(Instruction::I64Const(-1));
                self.emit(Instruction::I64Xor);
                self.emit(Instruction::LocalSet(local(dst)));
            }
            Op::Shift { op, dst, a, count } => {
                self.binary(dst, a, count, shift(op));
            }
            Op::ShiftImm { op, dst, a, amount } => {
                self.emit(Instruction::LocalGet(local(a)));
                self.emit(Instruction::I64Const(i64::from(amount)));
                self.emit(shift(op));
                self.emit(Instruction::LocalSet(local(dst)));
            }
            Op::Cmp { op, dst, a, b } => {
                self.emit(Instruction::LocalGet(local(a)));
                self.emit(Instruction::LocalGet(local(b)));
                self.emit(match op {
                    CmpOp::Eq => Instruction::I64Eq,
                    CmpOp::Ne => Instruction::I64Ne,
                    CmpOp::LtU => Instruction::I64LtU,
                    CmpOp::LeU => Instruction::I64LeU,
                    CmpOp::LtS => Instruction::I64LtS,
                    CmpOp::LeS => Instruction::I64LeS,
                });
                self.emit(Instruction::I64ExtendI32U);
                self.emit(Instruction::LocalSet(local(dst)));
            }
            Op::Float { op, dst, a, b } => {
                self.emit(Instruction::LocalGet(local(a)));
                self.emit(Instruction::F64ReinterpretI64);
                self.emit(Instruction::LocalGet(local(b)));
                self.emit(Instruction::F64ReinterpretI64);
                self.emit(match op {
                    FloatOp::Add => Instruction::F64Add,
                    FloatOp::Sub => Instruction::F64Sub,
                    FloatOp::Mul => Instruction::F64Mul,
                    FloatOp::Div => Instruction::F64Div,
                });
                self.emit(Instruction::I64ReinterpretF64);
                self.emit(Instruction::LocalSet(local(dst)));
            }
            Op::FloatCmp { op, dst, a, b } => {
                self.emit(Instruction::LocalGet(local(a)));
                self.emit(Instruction::F64ReinterpretI64);
                self.emit(Instruction::LocalGet(local(b)));
                self.emit(Instruction::F64ReinterpretI64);
                // IEEE: every comparison with a NaN is false but `ne`.
                self.emit(match op {
                    FloatCmp::Lt => Instruction::F64Lt,
                    FloatCmp::Le => Instruction::F64Le,
                    FloatCmp::Eq => Instruction::F64Eq,
                    FloatCmp::Ne => Instruction::F64Ne,
                });
                self.emit(Instruction::I64ExtendI32U);
                self.emit(Instruction::LocalSet(local(dst)));
            }
            Op::Call { function, arg } => self.call(function, Argument::Descriptor(arg))?,
            Op::ExitIfNonZero => self.exit_if_nonzero(),
            Op::Poll { function, block } => {
                // countdown -= 1; if it is now zero, poll.
                self.emit(Instruction::LocalGet(CONTEXT));
                self.emit(Instruction::LocalGet(CONTEXT));
                self.emit(Instruction::I64Load(COUNTDOWN));
                self.emit(Instruction::I64Const(1));
                self.emit(Instruction::I64Sub);
                self.emit(Instruction::LocalTee(SCRATCH));
                self.emit(Instruction::I64Store(COUNTDOWN));
                self.emit(Instruction::LocalGet(SCRATCH));
                self.emit(Instruction::I64Eqz);
                self.emit(Instruction::If(BlockType::Empty));
                self.call(function, Argument::Immediate(block))?;
                self.exit_if_nonzero();
                self.emit(Instruction::End);
            }
        }
        Ok(())
    }
}

const fn shift(op: ShiftOp) -> Instruction<'static> {
    match op {
        ShiftOp::Shl => Instruction::I64Shl,
        ShiftOp::Shr => Instruction::I64ShrU,
        ShiftOp::Sar => Instruction::I64ShrS,
    }
}

/// What a slot of a module the worker evicted answers, before running
/// anything: [`crate::wasm_jit::WASM_JIT_STATUS_UNKNOWN_KERNEL`], sign
/// extended, which no kernel returns.
#[cfg(target_arch = "wasm32")]
pub(crate) const UNKNOWN_KERNEL: u64 =
    crate::wasm_jit::WASM_JIT_STATUS_UNKNOWN_KERNEL as i64 as u64;

/// A program that keeps the interpreter: a browser whose WebAssembly JIT did
/// not qualify installs no module.
#[cfg(target_arch = "wasm32")]
pub(crate) struct Interpreted;

/// A program's module, installed in the worker: kernel `n` in function-table
/// slot `handle + n`, where the driver calls it directly.
#[cfg(target_arch = "wasm32")]
pub(crate) struct BrowserKernels {
    module: Box<[u8]>,
    /// The module's digest, by which the worker caches it and keeps its
    /// slots.
    cache_key: Box<str>,
    kernels: u32,
    handle: u32,
}

#[cfg(target_arch = "wasm32")]
impl BrowserKernels {
    /// Encode `functions` and install the module in the worker now.
    pub(crate) fn install(
        functions: &[&Function],
        kernels: &[super::runtime::Kernel],
    ) -> JitResult<Self> {
        let descriptors: Vec<&[u64]> = kernels
            .iter()
            .map(|kernel| &*kernel.descriptor_addresses)
            .collect();
        // On WebAssembly a function pointer is its function-table slot.
        let module = module(functions, &descriptors, |function| {
            u32::try_from(function).map_err(|_| encoding("a helper outside the function table"))
        })?
        .into_boxed_slice();
        let cache_key = blake3::hash(&module).to_hex().to_string().into_boxed_str();
        let kernels = u32::try_from(functions.len()).map_err(|_| encoding("kernel count"))?;
        let handle = crate::wasm_jit::install_kernel_module(&module, &cache_key, kernels).map_err(
            |detail| JitError::ExecutableMemory {
                detail: format!(
                    "the browser did not install the compiled digital processes: {detail}"
                )
                .into(),
            },
        )?;
        Ok(Self {
            module,
            cache_key,
            kernels,
            handle,
        })
    }

    /// Each kernel's entry, in order.
    pub(crate) fn entries(&self) -> Vec<super::runtime::KernelFn> {
        (0..self.kernels)
            .map(|index| {
                let slot = (self.handle + index) as usize;
                // Safety: on WebAssembly a function pointer is its
                // function-table slot, and the worker put this kernel, of
                // exactly this signature, there. The engine checks the slot
                // and the signature at every call.
                unsafe { std::mem::transmute::<usize, super::runtime::KernelFn>(slot) }
            })
            .collect()
    }
}

/// Install `program`'s module again after the worker evicted it. It returns
/// to its own slots, so every entry the program holds is good again.
#[cfg(target_arch = "wasm32")]
pub(crate) fn reinstall(program: &super::runtime::DigitalProgram) {
    let kernels = program
        ._image
        .downcast_ref::<BrowserKernels>()
        .expect("a compiled browser program keeps its module");
    match crate::wasm_jit::install_kernel_module(
        &kernels.module,
        &kernels.cache_key,
        kernels.kernels,
    ) {
        Ok(handle) if handle == kernels.handle => {}
        Ok(handle) => crate::wasm_jit::fail_kernel_call(&format!(
            "The compiled digital processes of module {} came back in slot {handle}, not {}.",
            kernels.cache_key, kernels.handle
        )),
        Err(detail) => crate::wasm_jit::fail_kernel_call(&format!(
            "The compiled digital processes of module {} could not be installed again: \
             {detail}.",
            kernels.cache_key
        )),
    }
}

/// End the run: `program`'s module is still missing after it was installed
/// again.
#[cfg(target_arch = "wasm32")]
#[cold]
pub(crate) fn still_missing(program: &super::runtime::DigitalProgram) -> ! {
    let key = program
        ._image
        .downcast_ref::<BrowserKernels>()
        .map_or("?", |kernels| &kernels.cache_key);
    crate::wasm_jit::fail_kernel_call(&format!(
        "The compiled digital processes of module {key} are missing after they were \
         installed again."
    ))
}
