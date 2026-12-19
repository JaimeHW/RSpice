//! The AArch64 encoding of compiled digital kernels.
//!
//! A translation of the LIR, instruction for instruction, as the x86-64
//! backend is: every semantic decision was made by the lowering. Each kernel
//! is one function in the frame shape [`super::unwind`] recognizes, so the
//! same DWARF and Windows ARM64 unwind publication covers it:
//!
//! ```text
//! bti c
//! stp x19, x20, [sp, #-16]!            ; x19 = context, x20 = cells
//! stp x29, x30, [sp, #-16]!
//! add x29, sp, #0
//! cmp w2, #entries; b.hs trap          ; the entry, checked against the table
//! adr x16, .; mov x17, #table - .; add x16, x16, x17
//! ldrsw x17, [x16, w2, uxtw #2]; add x16, x16, x17; br x16
//! trap: udf #0
//! ...blocks...
//! ldp x29, x30, [sp], #16
//! ldp x19, x20, [sp], #16
//! ret                                  ; status in x0
//! table: .word block - table, ...      ; after the function, outside it
//! ```
//!
//! The six temporaries are x0 and x9..x13, all caller-saved in AAPCS64 and
//! in the Windows and Apple variants of it, which is why a helper call may
//! clobber them; T0 is x0 so a helper's status lands where the LIR expects
//! it. x16 and x17 hold helper and table addresses, x14 a shifted cell
//! offset, and d0 and d1 the operands of binary64 arithmetic.
//!
//! A conditional branch reaches 1 MiB. A kernel longer than that is encoded
//! again with every conditional branch as an inverted one over an
//! unconditional `b`, which reaches 128 MiB.

#[cfg(target_arch = "aarch64")]
use super::super::runtime::ExecutableMemory;
use super::super::{JitError, JitResult};
use super::unwind::{A64UnwindFunction, analyze_function};
use crate::jit::digital::lir::{
    BinOp, CmpOp, FloatCmp, FloatOp, Function, Label, Op, Reg, ShiftOp, Terminator, cell_offset,
};
use crate::native::model::CodeOffset;

/// A general register by number; 31 is `xzr` or `sp` by position.
type X = u32;

const X0: X = 0;
const X1: X = 1;
const X2: X = 2;
const X14: X = 14;
const X16: X = 16;
const X17: X = 17;
const X19: X = 19;
const X20: X = 20;
const XZR: X = 31;

/// The machine register of a temporary.
const fn reg(temp: Reg) -> X {
    match temp {
        Reg::T0 => X0,
        Reg::T1 => 9,
        Reg::T2 => 10,
        Reg::T3 => 11,
        Reg::T4 => 12,
        Reg::T5 => 13,
    }
}

/// Condition codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cond {
    Eq = 0,
    Ne = 1,
    Hs = 2,
    Lo = 3,
    Mi = 4,
    Ls = 9,
    Lt = 11,
    Le = 13,
}

impl Cond {
    const fn bits(self) -> u32 {
        self as u32
    }

    /// The condition that holds exactly when `self` does not.
    const fn invert(self) -> u32 {
        self as u32 ^ 1
    }
}

const BTI_C: u32 = 0xD503_245F;
const BTI_J: u32 = 0xD503_249F;
const STP_X19_X20_PRE_16: u32 = 0xA9BF_53F3;
const STP_X29_X30_PRE_16: u32 = 0xA9BF_7BFD;
const ADD_X29_SP_0: u32 = 0x9100_03FD;
const LDP_X29_X30_POST_16: u32 = 0xA8C1_7BFD;
const LDP_X19_X20_POST_16: u32 = 0xA8C1_53F3;
const RET: u32 = 0xD65F_03C0;
const UDF_0: u32 = 0x0000_0000;

/// The largest byte offset `ldr`/`str` (unsigned offset) encodes for a
/// doubleword: twelve bits of eight-byte units.
const MAX_SCALED_OFFSET: u32 = 4095 * 8;

/// The reach of a 19-bit word displacement, in words, either way.
const COND_REACH_WORDS: i64 = 1 << 18;
/// The reach of a 26-bit word displacement, in words, either way.
const JUMP_REACH_WORDS: i64 = 1 << 25;

fn encoding(detail: impl Into<smol_str::SmolStr>) -> JitError {
    JitError::Encoding {
        model: "digital-aarch64".into(),
        detail: detail.into(),
    }
}

/// Kernels encoded and not yet executable: their bytes, where each one
/// starts, and each one's unwind shape.
pub(crate) struct EncodedKernels {
    pub(crate) code: Vec<u8>,
    pub(crate) starts: Vec<usize>,
    pub(crate) unwind: Vec<A64UnwindFunction>,
}

/// Encode `functions`, one kernel each, into one image.
pub(crate) fn encode(functions: &[&Function]) -> JitResult<EncodedKernels> {
    let mut code = Vec::new();
    let mut starts = Vec::with_capacity(functions.len());
    let mut unwind = Vec::with_capacity(functions.len());
    for function in functions {
        let start = code.len();
        let kernel = match Kernel::encode(function, false) {
            Err(Reach) => Kernel::encode(function, true)
                .map_err(|Reach| encoding("a kernel is past the 128 MiB reach of a branch"))?,
            Ok(kernel) => kernel,
        }?;
        let function_bytes = kernel.function_words * 4;
        for word in &kernel.words {
            code.extend_from_slice(&word.to_le_bytes());
        }
        unwind.push(analyze_function(
            CodeOffset::new(start),
            &code[start..start + function_bytes],
            "digital kernel",
        )?);
        starts.push(start);
    }
    Ok(EncodedKernels {
        code,
        starts,
        unwind,
    })
}

/// Kernels in executable memory, and where each one starts.
#[cfg(target_arch = "aarch64")]
pub(crate) struct DigitalImage {
    pub(crate) memory: ExecutableMemory,
    pub(crate) starts: Vec<usize>,
}

/// Encode and publish `functions`, one kernel each, in one image, with the
/// platform's unwind metadata registered for every kernel.
#[cfg(target_arch = "aarch64")]
pub(crate) fn publish(functions: &[&Function]) -> JitResult<DigitalImage> {
    let EncodedKernels {
        code,
        starts,
        unwind,
    } = encode(functions)?;
    #[cfg(windows)]
    let memory = {
        let mut image = code;
        let runtime_functions = super::unwind::append_windows_unwind_data(&mut image, &unwind)?;
        ExecutableMemory::allocate_with_aarch64_unwind(&image, &runtime_functions)?
    };
    #[cfg(unix)]
    let memory = ExecutableMemory::allocate_with_aarch64_unwind(&code, &unwind)?;
    #[cfg(not(any(unix, windows)))]
    let memory = {
        let _ = &unwind;
        ExecutableMemory::allocate(&code)?
    };
    Ok(DigitalImage { memory, starts })
}

/// A branch out of reach of its short form: encode the kernel again, long.
struct Reach;

/// Where a patched branch goes.
#[derive(Debug, Clone, Copy)]
enum Target {
    Block(Label),
    Epilogue,
    Trap,
}

#[derive(Debug, Clone, Copy)]
enum PatchKind {
    /// `b`: 26 bits.
    Jump,
    /// `b.cond` or `cbz`/`cbnz`: 19 bits at bit 5.
    Conditional,
}

struct Patch {
    at: usize,
    kind: PatchKind,
    target: Target,
}

/// One kernel's words: the function, then its entry table.
struct Kernel {
    words: Vec<u32>,
    function_words: usize,
}

/// The words of one kernel under construction.
struct Asm {
    words: Vec<u32>,
    patches: Vec<Patch>,
    /// Every conditional branch as an inverted one over a `b`.
    far: bool,
}

impl Kernel {
    fn encode(function: &Function, far: bool) -> Result<JitResult<Self>, Reach> {
        let mut asm = Asm {
            words: Vec::new(),
            patches: Vec::new(),
            far,
        };
        asm.words
            .extend_from_slice(&[BTI_C, STP_X19_X20_PRE_16, STP_X29_X30_PRE_16, ADD_X29_SP_0]);
        asm.mov(X19, X0);
        asm.mov(X20, X1);
        let Ok(count) = u32::try_from(function.entries.len()) else {
            return Ok(Err(encoding("entry count")));
        };
        if count <= 0xFFF {
            // cmp w2, #count
            asm.emit(0x7100_001F | (count << 10) | (X2 << 5));
        } else {
            asm.mov_w(X16, count);
            // cmp w2, w16
            asm.emit(0x6B00_001F | (X16 << 16) | (X2 << 5));
        }
        asm.branch_if(Cond::Hs, Target::Trap);
        // adr x16, .
        let anchor = asm.words.len();
        asm.emit(0x1000_0000 | X16);
        // movz x17, #lo; movk x17, #hi, lsl #16: the table's distance, set
        // once the function's length is known.
        let distance_at = asm.words.len();
        asm.emit(0);
        asm.emit(0);
        // add x16, x16, x17
        asm.emit(0x8B00_0000 | (X17 << 16) | (X16 << 5) | X16);
        // ldrsw x17, [x16, w2, uxtw #2]
        asm.emit(0xB8A0_5800 | (X2 << 16) | (X16 << 5) | X17);
        // add x16, x16, x17; br x16
        asm.emit(0x8B00_0000 | (X17 << 16) | (X16 << 5) | X16);
        asm.emit(0xD61F_0000 | (X16 << 5));
        let trap = asm.words.len();
        asm.emit(UDF_0);

        let mut entered = vec![false; function.blocks.len()];
        for entry in &function.entries {
            match entered.get_mut(*entry as usize) {
                Some(slot) => *slot = true,
                None => return Ok(Err(encoding("an entry names no block"))),
            }
        }
        let mut placed = vec![0usize; function.blocks.len()];
        for (index, block) in function.blocks.iter().enumerate() {
            placed[index] = asm.words.len();
            if entered[index] {
                // The table reaches an entry by `br`.
                asm.emit(BTI_J);
            }
            for op in &block.ops {
                asm.op(op);
            }
            let next = (index + 1) as Label;
            match block.terminator {
                Terminator::Jump(target) => {
                    if target != next {
                        asm.jump(Target::Block(target));
                    }
                }
                Terminator::Branch {
                    cond,
                    nonzero,
                    zero,
                } => {
                    asm.branch_nonzero(reg(cond), Target::Block(nonzero));
                    if zero != next {
                        asm.jump(Target::Block(zero));
                    }
                }
                Terminator::Exit(status) => {
                    asm.imm(X0, status);
                    asm.jump(Target::Epilogue);
                }
                Terminator::ExitT0 => asm.jump(Target::Epilogue),
            }
        }
        let epilogue = asm.words.len();
        asm.words
            .extend_from_slice(&[LDP_X29_X30_POST_16, LDP_X19_X20_POST_16, RET]);
        let function_words = asm.words.len();

        // The table, after the function so its unwind range stays code.
        let table = asm.words.len();
        for entry in &function.entries {
            let relative = (placed[*entry as usize] as i64 - table as i64) * 4;
            let Ok(relative) = i32::try_from(relative) else {
                return Ok(Err(encoding("an entry is out of reach of its table")));
            };
            asm.words.push(relative as u32);
        }
        let Ok(distance) = u32::try_from((table - anchor) * 4) else {
            return Ok(Err(encoding("a table is out of reach of its kernel")));
        };
        asm.words[distance_at] = 0xD280_0000 | ((distance & 0xFFFF) << 5) | X17;
        asm.words[distance_at + 1] = 0xF2A0_0000 | ((distance >> 16) << 5) | X17;

        for patch in std::mem::take(&mut asm.patches) {
            let target = match patch.target {
                Target::Block(label) => match placed.get(label as usize) {
                    Some(&at) => at,
                    None => return Ok(Err(encoding("a branch names no block"))),
                },
                Target::Epilogue => epilogue,
                Target::Trap => trap,
            };
            let displacement = target as i64 - patch.at as i64;
            let word = &mut asm.words[patch.at];
            match patch.kind {
                PatchKind::Jump => {
                    if !(-JUMP_REACH_WORDS..JUMP_REACH_WORDS).contains(&displacement) {
                        return Err(Reach);
                    }
                    *word |= (displacement as u32) & 0x03FF_FFFF;
                }
                PatchKind::Conditional => {
                    if !(-COND_REACH_WORDS..COND_REACH_WORDS).contains(&displacement) {
                        return Err(Reach);
                    }
                    *word |= ((displacement as u32) & 0x7_FFFF) << 5;
                }
            }
        }
        Ok(Ok(Kernel {
            words: asm.words,
            function_words,
        }))
    }
}

impl Asm {
    fn emit(&mut self, word: u32) {
        self.words.push(word);
    }

    fn patch(&mut self, word: u32, kind: PatchKind, target: Target) {
        self.patches.push(Patch {
            at: self.words.len(),
            kind,
            target,
        });
        self.emit(word);
    }

    /// `b target`.
    fn jump(&mut self, target: Target) {
        self.patch(0x1400_0000, PatchKind::Jump, target);
    }

    /// `b.cond target`.
    fn branch_if(&mut self, cond: Cond, target: Target) {
        if self.far {
            // b.!cond +8; b target
            self.emit(0x5400_0000 | (2 << 5) | cond.invert());
            self.jump(target);
        } else {
            self.patch(0x5400_0000 | cond.bits(), PatchKind::Conditional, target);
        }
    }

    /// `cbnz x, target`.
    fn branch_nonzero(&mut self, register: X, target: Target) {
        if self.far {
            // cbz x, +8; b target
            self.emit(0xB400_0000 | (2 << 5) | register);
            self.jump(target);
        } else {
            self.patch(0xB500_0000 | register, PatchKind::Conditional, target);
        }
    }

    /// `mov dst, src` (`orr dst, xzr, src`).
    fn mov(&mut self, dst: X, src: X) {
        if dst != src {
            self.emit(0xAA00_03E0 | (src << 16) | dst);
        }
    }

    /// `dst = value` in the fewest `movz`/`movn`/`movk`.
    fn imm(&mut self, dst: X, value: u64) {
        let halves = [0, 1, 2, 3].map(|index| ((value >> (16 * index)) & 0xFFFF) as u32);
        let ones = halves.iter().filter(|&&half| half == 0xFFFF).count();
        let zeros = halves.iter().filter(|&&half| half == 0).count();
        if ones > zeros {
            // movn writes the complement, so 0xFFFF halves come for free.
            let first = halves.iter().position(|&half| half != 0xFFFF).unwrap_or(0);
            let inverted = !halves[first] & 0xFFFF;
            self.emit(0x9280_0000 | ((first as u32) << 21) | (inverted << 5) | dst);
            for (index, &half) in halves.iter().enumerate().skip(first + 1) {
                if half != 0xFFFF {
                    self.emit(0xF280_0000 | ((index as u32) << 21) | (half << 5) | dst);
                }
            }
        } else {
            let first = halves.iter().position(|&half| half != 0).unwrap_or(0);
            self.emit(0xD280_0000 | ((first as u32) << 21) | (halves[first] << 5) | dst);
            for (index, &half) in halves.iter().enumerate().skip(first + 1) {
                if half != 0 {
                    self.emit(0xF280_0000 | ((index as u32) << 21) | (half << 5) | dst);
                }
            }
        }
    }

    /// `w_dst = value`.
    fn mov_w(&mut self, dst: X, value: u32) {
        self.emit(0x5280_0000 | ((value & 0xFFFF) << 5) | dst);
        if value >> 16 != 0 {
            self.emit(0x7280_0000 | (1 << 21) | ((value >> 16) << 5) | dst);
        }
    }

    /// `ldr`/`str` of `register` at `[x20 + offset]`.
    fn cells(&mut self, store: bool, register: X, offset: u32) {
        if offset <= MAX_SCALED_OFFSET {
            let base = if store { 0xF900_0000 } else { 0xF940_0000 };
            self.emit(base | ((offset / 8) << 10) | (X20 << 5) | register);
        } else {
            self.imm(X14, u64::from(offset));
            // ldr/str register, [x20, x14]
            let base = if store { 0xF820_6800 } else { 0xF860_6800 };
            self.emit(base | (X14 << 16) | (X20 << 5) | register);
        }
    }

    /// `cset dst, cond`.
    fn cset(&mut self, dst: X, cond: Cond) {
        // csinc dst, xzr, xzr, !cond
        self.emit(0x9A9F_07E0 | (cond.invert() << 12) | dst);
    }

    /// d0 = a, d1 = b.
    fn float_operands(&mut self, a: X, b: X) {
        // fmov d0, a; fmov d1, b
        self.emit(0x9E67_0000 | (a << 5));
        self.emit(0x9E67_0000 | (b << 5) | 1);
    }

    fn call(&mut self, function: usize, arg: u64) {
        self.mov(X0, X19);
        self.imm(X1, arg);
        self.imm(X16, function as u64);
        // blr x16
        self.emit(0xD63F_0000 | (X16 << 5));
    }

    fn op(&mut self, op: &Op) {
        match *op {
            Op::Load { dst, cell, half } => self.cells(false, reg(dst), cell_offset(cell, half)),
            Op::Store { cell, half, src } => self.cells(true, reg(src), cell_offset(cell, half)),
            Op::Imm { dst, value } => self.imm(reg(dst), value),
            Op::Mov { dst, src } => self.mov(reg(dst), reg(src)),
            Op::Bin { op, dst, a, b } => {
                let (d, n, m) = (reg(dst), reg(a), reg(b));
                let word = match op {
                    BinOp::Add => 0x8B00_0000,
                    BinOp::Sub => 0xCB00_0000,
                    BinOp::And => 0x8A00_0000,
                    BinOp::Or => 0xAA00_0000,
                    BinOp::Xor => 0xCA00_0000,
                    // madd d, n, m, xzr
                    BinOp::Mul => 0x9B00_7C00,
                };
                self.emit(word | (m << 16) | (n << 5) | d);
            }
            Op::Not { dst, a } => {
                // orn dst, xzr, a
                self.emit(0xAA20_03E0 | (reg(a) << 16) | reg(dst));
            }
            Op::Shift { op, dst, a, count } => {
                let word = match op {
                    ShiftOp::Shl => 0x9AC0_2000,
                    ShiftOp::Shr => 0x9AC0_2400,
                    ShiftOp::Sar => 0x9AC0_2800,
                };
                self.emit(word | (reg(count) << 16) | (reg(a) << 5) | reg(dst));
            }
            Op::ShiftImm { op, dst, a, amount } => {
                let amount = u32::from(amount & 63);
                let (word, immr, imms) = match op {
                    // ubfm dst, a, #(64 - amount) % 64, #63 - amount
                    ShiftOp::Shl => (0xD340_0000, (64 - amount) & 63, 63 - amount),
                    // ubfm dst, a, #amount, #63
                    ShiftOp::Shr => (0xD340_0000, amount, 63),
                    // sbfm dst, a, #amount, #63
                    ShiftOp::Sar => (0x9340_0000, amount, 63),
                };
                self.emit(word | (immr << 16) | (imms << 10) | (reg(a) << 5) | reg(dst));
            }
            Op::Cmp { op, dst, a, b } => {
                // cmp a, b (subs xzr, a, b)
                self.emit(0xEB00_0000 | (reg(b) << 16) | (reg(a) << 5) | XZR);
                let cond = match op {
                    CmpOp::Eq => Cond::Eq,
                    CmpOp::Ne => Cond::Ne,
                    CmpOp::LtU => Cond::Lo,
                    CmpOp::LeU => Cond::Ls,
                    CmpOp::LtS => Cond::Lt,
                    CmpOp::LeS => Cond::Le,
                };
                self.cset(reg(dst), cond);
            }
            Op::Float { op, dst, a, b } => {
                self.float_operands(reg(a), reg(b));
                let word = match op {
                    FloatOp::Mul => 0x1E60_0800,
                    FloatOp::Div => 0x1E60_1800,
                    FloatOp::Add => 0x1E60_2800,
                    FloatOp::Sub => 0x1E60_3800,
                };
                // op d0, d0, d1
                self.emit(word | (1 << 16));
                // fmov dst, d0
                self.emit(0x9E66_0000 | reg(dst));
            }
            Op::FloatCmp { op, dst, a, b } => {
                self.float_operands(reg(a), reg(b));
                // fcmp d0, d1: unordered sets C and V, so `mi` and `ls` are
                // false for a NaN, `eq` is false and `ne` true.
                self.emit(0x1E60_2000 | (1 << 16));
                let cond = match op {
                    FloatCmp::Lt => Cond::Mi,
                    FloatCmp::Le => Cond::Ls,
                    FloatCmp::Eq => Cond::Eq,
                    FloatCmp::Ne => Cond::Ne,
                };
                self.cset(reg(dst), cond);
            }
            Op::Call { function, arg } => self.call(function, arg),
            Op::ExitIfNonZero => self.branch_nonzero(X0, Target::Epilogue),
            Op::Poll { function, block } => {
                // ldr x17, [x19]; subs x17, x17, #1; str x17, [x19]
                self.emit(0xF940_0000 | (X19 << 5) | X17);
                self.emit(0xF100_0400 | (X17 << 5) | X17);
                self.emit(0xF900_0000 | (X19 << 5) | X17);
                // b.ne past the call
                let skip = self.words.len();
                self.emit(0x5400_0000 | Cond::Ne.bits());
                self.call(function, block);
                self.branch_nonzero(X0, Target::Epilogue);
                let displacement = (self.words.len() - skip) as u32;
                self.words[skip] |= (displacement & 0x7_FFFF) << 5;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jit::digital::lir::{Block, Half};

    fn words(asm: impl FnOnce(&mut Asm)) -> Vec<u32> {
        let mut encoder = Asm {
            words: Vec::new(),
            patches: Vec::new(),
            far: false,
        };
        asm(&mut encoder);
        encoder.words
    }

    /// Each form, against what the LLVM AArch64 assembler encodes for the
    /// instruction in the comment.
    #[test]
    fn digital_aarch64_encodings_match_the_reference_assembler() {
        let op = |op: Op| words(|asm| asm.op(&op));
        use Reg::*;
        // ldr x9, [x20, #24]
        assert_eq!(
            op(Op::Load {
                dst: T1,
                cell: 1,
                half: Half::B
            }),
            [0xF9400E89]
        );
        // str x0, [x20, #32760]
        assert_eq!(
            op(Op::Store {
                cell: 2047,
                half: Half::B,
                src: T0
            }),
            [0xF93FFE80]
        );
        // mov x14, #32768; ldr x13, [x20, x14]
        assert_eq!(
            op(Op::Load {
                dst: T5,
                cell: 2048,
                half: Half::A
            }),
            [0xD290000E, 0xF86E6A8D]
        );
        // mov x14, #32776; str x10, [x20, x14]
        assert_eq!(
            op(Op::Store {
                cell: 2048,
                half: Half::B,
                src: T2
            }),
            [0xD290010E, 0xF82E6A8A]
        );
        // movz x11, #0
        assert_eq!(op(Op::Imm { dst: T3, value: 0 }), [0xD280000B]);
        // movn x11, #0
        assert_eq!(
            op(Op::Imm {
                dst: T3,
                value: u64::MAX
            }),
            [0x9280000B]
        );
        // movz x0, #0x5678; movk x0, #0x1234, lsl #32
        assert_eq!(
            op(Op::Imm {
                dst: T0,
                value: 0x1234_0000_5678
            }),
            [0xD28ACF00, 0xF2C24680]
        );
        // movn x12, #0xfffe; movk x12, #0xedcc, lsl #16
        assert_eq!(
            op(Op::Imm {
                dst: T4,
                value: 0xFFFF_FFFF_EDCC_0001
            }),
            [0x929FFFCC, 0xF2BDB98C]
        );
        // mov x9, x13
        assert_eq!(op(Op::Mov { dst: T1, src: T5 }), [0xAA0D03E9]);
        let bin = |op| {
            words(|asm| {
                asm.op(&Op::Bin {
                    op,
                    dst: T2,
                    a: T3,
                    b: T0,
                })
            })
        };
        // add/sub/and/orr/eor x10, x11, x0; mul x10, x11, x0
        assert_eq!(bin(BinOp::Add), [0x8B00016A]);
        assert_eq!(bin(BinOp::Sub), [0xCB00016A]);
        assert_eq!(bin(BinOp::And), [0x8A00016A]);
        assert_eq!(bin(BinOp::Or), [0xAA00016A]);
        assert_eq!(bin(BinOp::Xor), [0xCA00016A]);
        assert_eq!(bin(BinOp::Mul), [0x9B007D6A]);
        // mvn x0, x9
        assert_eq!(op(Op::Not { dst: T0, a: T1 }), [0xAA2903E0]);
        let shift = |op| {
            words(|asm| {
                asm.op(&Op::Shift {
                    op,
                    dst: T1,
                    a: T2,
                    count: T5,
                })
            })
        };
        // lsl/lsr/asr x9, x10, x13
        assert_eq!(shift(ShiftOp::Shl), [0x9ACD2149]);
        assert_eq!(shift(ShiftOp::Shr), [0x9ACD2549]);
        assert_eq!(shift(ShiftOp::Sar), [0x9ACD2949]);
        let shift_imm = |op, amount| {
            words(|asm| {
                asm.op(&Op::ShiftImm {
                    op,
                    dst: T4,
                    a: T0,
                    amount,
                })
            })
        };
        // lsl x12, x0, #1; lsl x12, x0, #63; lsr x12, x0, #7; asr x12, x0, #63
        assert_eq!(shift_imm(ShiftOp::Shl, 1), [0xD37FF80C]);
        assert_eq!(shift_imm(ShiftOp::Shl, 63), [0xD341000C]);
        assert_eq!(shift_imm(ShiftOp::Shr, 7), [0xD347FC0C]);
        assert_eq!(shift_imm(ShiftOp::Sar, 63), [0x937FFC0C]);
        let cmp = |op| {
            words(|asm| {
                asm.op(&Op::Cmp {
                    op,
                    dst: T3,
                    a: T1,
                    b: T2,
                })
            })
        };
        // cmp x9, x10; cset x11, eq/ne/lo/ls/lt/le
        assert_eq!(cmp(CmpOp::Eq), [0xEB0A013F, 0x9A9F17EB]);
        assert_eq!(cmp(CmpOp::Ne), [0xEB0A013F, 0x9A9F07EB]);
        assert_eq!(cmp(CmpOp::LtU), [0xEB0A013F, 0x9A9F27EB]);
        assert_eq!(cmp(CmpOp::LeU), [0xEB0A013F, 0x9A9F87EB]);
        assert_eq!(cmp(CmpOp::LtS), [0xEB0A013F, 0x9A9FA7EB]);
        assert_eq!(cmp(CmpOp::LeS), [0xEB0A013F, 0x9A9FC7EB]);
        let float = |op| {
            words(|asm| {
                asm.op(&Op::Float {
                    op,
                    dst: T5,
                    a: T0,
                    b: T4,
                })
            })
        };
        // fmov d0, x0; fmov d1, x12; f<op> d0, d0, d1; fmov x13, d0
        assert_eq!(
            float(FloatOp::Add),
            [0x9E670000, 0x9E670181, 0x1E612800, 0x9E66000D]
        );
        assert_eq!(
            float(FloatOp::Sub),
            [0x9E670000, 0x9E670181, 0x1E613800, 0x9E66000D]
        );
        assert_eq!(
            float(FloatOp::Mul),
            [0x9E670000, 0x9E670181, 0x1E610800, 0x9E66000D]
        );
        assert_eq!(
            float(FloatOp::Div),
            [0x9E670000, 0x9E670181, 0x1E611800, 0x9E66000D]
        );
        let float_cmp = |op| {
            words(|asm| {
                asm.op(&Op::FloatCmp {
                    op,
                    dst: T0,
                    a: T1,
                    b: T2,
                })
            })
        };
        // fmov d0, x9; fmov d1, x10; fcmp d0, d1; cset x0, mi/ls/eq/ne
        assert_eq!(
            float_cmp(FloatCmp::Lt),
            [0x9E670120, 0x9E670141, 0x1E612000, 0x9A9F57E0]
        );
        assert_eq!(
            float_cmp(FloatCmp::Le),
            [0x9E670120, 0x9E670141, 0x1E612000, 0x9A9F87E0]
        );
        assert_eq!(
            float_cmp(FloatCmp::Eq),
            [0x9E670120, 0x9E670141, 0x1E612000, 0x9A9F17E0]
        );
        assert_eq!(
            float_cmp(FloatCmp::Ne),
            [0x9E670120, 0x9E670141, 0x1E612000, 0x9A9F07E0]
        );
        // mov x0, x19; movz x1, #7; movz x16, #0xbeef; movk x16, #0xdead,
        // lsl #16; blr x16
        assert_eq!(
            op(Op::Call {
                function: 0xDEAD_BEEF,
                arg: 7
            }),
            [0xAA1303E0, 0xD28000E1, 0xD297DDF0, 0xF2BBD5B0, 0xD63F0200]
        );
        // ldr x17, [x19]; subs x17, x17, #1; str x17, [x19]; b.ne +7 words;
        // mov x0, x19; movz x1, #3; movz x16, #0x40; blr x16; cbnz x0, <patched>
        assert_eq!(
            op(Op::Poll {
                function: 0x40,
                block: 3
            }),
            [
                0xF9400271, 0xF1000631, 0xF9000271, 0x540000C1, 0xAA1303E0, 0xD2800061, 0xD2800810,
                0xD63F0200, 0xB5000000
            ]
        );
    }

    /// The fixed words of the frame and the dispatch, against the
    /// reference assembler, and the table they index.
    #[test]
    fn digital_aarch64_kernel_frame_and_dispatch() {
        let function = Function {
            blocks: vec![
                Block {
                    ops: vec![],
                    terminator: Terminator::Exit(5),
                },
                Block {
                    ops: vec![],
                    terminator: Terminator::ExitT0,
                },
            ],
            entries: vec![1, 0],
        };
        let kernel = Kernel::encode(&function, false)
            .ok()
            .expect("in reach")
            .expect("encodes");
        let words = &kernel.words;
        assert_eq!(
            &words[..16],
            &[
                0xD503245F, // bti c
                0xA9BF53F3, // stp x19, x20, [sp, #-16]!
                0xA9BF7BFD, // stp x29, x30, [sp, #-16]!
                0x910003FD, // mov x29, sp
                0xAA0003F3, // mov x19, x0
                0xAA0103F4, // mov x20, x1
                0x7100085F, // cmp w2, #2
                0x54000102, // b.hs trap (+8 words)
                0x10000010, // adr x16, .
                0xD2800811, // movz x17, #64: the table is 16 words past the adr
                0xF2A00011, // movk x17, #0, lsl #16
                0x8B110210, // add x16, x16, x17
                0xB8A25A11, // ldrsw x17, [x16, w2, uxtw #2]
                0x8B110210, // add x16, x16, x17
                0xD61F0200, // br x16
                0x00000000, // udf #0
            ]
        );
        // Block 0: bti j; movz x0, #5; b epilogue. Block 1: bti j; b epilogue.
        assert_eq!(
            &words[16..21],
            &[0xD503249F, 0xD28000A0, 0x14000003, 0xD503249F, 0x14000001]
        );
        assert_eq!(&words[21..24], &[0xA8C17BFD, 0xA8C153F3, 0xD65F03C0]);
        assert_eq!(kernel.function_words, 24);
        // The table: block 1 then block 0, relative to the table.
        let table = 24;
        assert_eq!(words[table] as i32, (19 - table as i32) * 4);
        assert_eq!(words[table + 1] as i32, (16 - table as i32) * 4);
        assert_eq!(words[9], 0xD2800011 | ((((table - 8) * 4) as u32) << 5));
    }

    /// A kernel past a conditional branch's reach is encoded long, and its
    /// unwind shape still derives from its words.
    #[test]
    fn digital_aarch64_long_kernel_uses_far_branches() {
        let filler = vec![
            Op::Imm {
                dst: Reg::T1,
                value: 1,
            };
            (COND_REACH_WORDS as usize) + 16
        ];
        let function = Function {
            blocks: vec![
                Block {
                    ops: vec![Op::Imm {
                        dst: Reg::T0,
                        value: 1,
                    }],
                    terminator: Terminator::Branch {
                        cond: Reg::T0,
                        nonzero: 2,
                        zero: 1,
                    },
                },
                Block {
                    ops: filler,
                    terminator: Terminator::Exit(0),
                },
                Block {
                    ops: vec![],
                    terminator: Terminator::Exit(1),
                },
            ],
            entries: vec![0],
        };
        assert!(Kernel::encode(&function, false).is_err());
        let encoded = encode(&[&function]).expect("encodes long");
        assert_eq!(encoded.starts, [0]);
        assert_eq!(encoded.unwind.len(), 1);
    }
}
