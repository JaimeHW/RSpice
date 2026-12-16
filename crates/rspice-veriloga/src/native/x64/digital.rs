//! The x86-64 encoding of compiled digital kernels.
//!
//! A translation of the LIR, instruction for instruction: every semantic
//! decision was made by the lowering. Each kernel is one function with one
//! prologue, a jump table over its entries, and one epilogue:
//!
//! ```text
//! push rbx; push r12; sub rsp, 40      ; rbx = context, r12 = cells
//! jmp [table + entry]                  ; entry checked against the table
//! ...blocks...
//! add rsp, 40; pop r12; pop rbx; ret   ; status in rax
//! ```
//!
//! The six temporaries are rax, rdx, r8, r9, r10 and r11, all volatile in
//! both the Windows and the System V convention, which is why a helper call
//! may clobber them. rcx is the shift count and scratch. The 40-byte frame
//! is the Windows home area plus alignment; System V ignores it.

use super::super::model::CodeOffset;
use super::super::runtime::ExecutableMemory;
use super::super::{JitError, JitResult};
use crate::jit::digital::lir::{
    BinOp, CmpOp, FloatCmp, FloatOp, Function, Label, Op, Reg, ShiftOp, Terminator, cell_offset,
};

const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
#[cfg(not(windows))]
const RSI: u8 = 6;
#[cfg(not(windows))]
const RDI: u8 = 7;
const R8: u8 = 8;
const R12: u8 = 12;

/// The machine register of a temporary.
const fn reg(temp: Reg) -> u8 {
    match temp {
        Reg::T0 => RAX,
        Reg::T1 => RDX,
        Reg::T2 => R8,
        Reg::T3 => 9,
        Reg::T4 => 10,
        Reg::T5 => 11,
    }
}

/// The first two integer arguments and the third, as the host passes them.
#[cfg(windows)]
const ARGS: [u8; 3] = [RCX, RDX, R8];
#[cfg(not(windows))]
const ARGS: [u8; 3] = [RDI, RSI, RDX];

const FRAME_BYTES: u8 = 40;
/// Bytes of `push rbx; push r12; sub rsp, 40`.
const PROLOGUE_BYTES: u8 = 7;

/// Condition codes.
const CC_B: u8 = 0x2;
const CC_AE: u8 = 0x3;
const CC_E: u8 = 0x4;
const CC_NE: u8 = 0x5;
const CC_BE: u8 = 0x6;
const CC_A: u8 = 0x7;
const CC_P: u8 = 0xA;
const CC_NP: u8 = 0xB;
const CC_L: u8 = 0xC;
const CC_LE: u8 = 0xE;

/// Kernels in executable memory, and where each one starts.
pub(crate) struct DigitalImage {
    pub(crate) memory: ExecutableMemory,
    pub(crate) starts: Vec<usize>,
}

/// Encode and publish `functions`, one kernel each, in one image.
pub(crate) fn publish(functions: &[&Function]) -> JitResult<DigitalImage> {
    let mut asm = Asm::default();
    let mut starts = Vec::with_capacity(functions.len());
    #[cfg_attr(
        not(all(windows, target_arch = "x86_64")),
        allow(unused_mut, unused_variables)
    )]
    let mut unwind = Vec::with_capacity(functions.len());
    for function in functions {
        let start = asm.code.len();
        starts.push(start);
        asm.kernel(function)?;
        unwind.push((start, asm.code.len()));
    }
    let code = asm.code;
    #[cfg(all(windows, target_arch = "x86_64"))]
    let memory = {
        let pending: Vec<_> = unwind
            .iter()
            .map(|(begin, end)| super::PendingWindowsX64UnwindFunction {
                begin: CodeOffset::new(*begin),
                end: CodeOffset::new(*end),
                info: unwind_info(),
            })
            .collect();
        let mut image = code;
        let functions = super::append_windows_x64_unwind_metadata(&mut image, &pending)?;
        ExecutableMemory::allocate_with_windows_unwind(&image, &functions)?
    };
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    let memory = {
        let _ = (&unwind, CodeOffset::new(0));
        ExecutableMemory::allocate(&code)?
    };
    Ok(DigitalImage { memory, starts })
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn unwind_info() -> super::WindowsX64UnwindInfo {
    use super::WindowsX64UnwindOperation::{AllocateStack, PushNonvolatile};
    super::WindowsX64UnwindInfo {
        prologue_size: PROLOGUE_BYTES,
        frame_register: 0,
        operations: vec![
            PushNonvolatile {
                code_offset: 1,
                register: RBX,
            },
            PushNonvolatile {
                code_offset: 3,
                register: R12,
            },
            AllocateStack {
                code_offset: PROLOGUE_BYTES,
                size: u32::from(FRAME_BYTES),
            },
        ],
    }
}

fn encoding(detail: impl Into<smol_str::SmolStr>) -> JitError {
    JitError::Encoding {
        model: "digital-x64".into(),
        detail: detail.into(),
    }
}

#[derive(Default)]
struct Asm {
    code: Vec<u8>,
}

/// A rel32 field to fill once its target is placed.
struct Patch {
    at: usize,
    target: Target,
}

enum Target {
    Block(Label),
    Epilogue,
    Trap,
}

const fn rex(w: bool, r: u8, x: u8, b: u8) -> u8 {
    0x40 | (w as u8) << 3 | ((r >> 3) & 1) << 2 | ((x >> 3) & 1) << 1 | ((b >> 3) & 1)
}

const fn modrm(md: u8, reg: u8, rm: u8) -> u8 {
    md << 6 | (reg & 7) << 3 | (rm & 7)
}

impl Asm {
    fn bytes(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }

    fn rel32(&mut self) -> usize {
        let at = self.code.len();
        self.bytes(&[0; 4]);
        at
    }

    /// `op r/m64(rm), r64(reg)`.
    fn rr(&mut self, opcode: u8, rm: u8, reg: u8) {
        self.bytes(&[rex(true, reg, 0, rm), opcode, modrm(3, reg, rm)]);
    }

    fn mov(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.rr(0x89, dst, src);
        }
    }

    fn imm(&mut self, dst: u8, value: u64) {
        if value == 0 {
            // xor r32, r32 zero-extends.
            if dst >= 8 {
                self.bytes(&[rex(false, dst, 0, dst)]);
            }
            self.bytes(&[0x31, modrm(3, dst, dst)]);
        } else if value <= u64::from(u32::MAX) {
            if dst >= 8 {
                self.bytes(&[rex(false, 0, 0, dst)]);
            }
            self.bytes(&[0xB8 + (dst & 7)]);
            self.bytes(&(value as u32).to_le_bytes());
        } else if i32::try_from(value as i64).is_ok() {
            self.bytes(&[rex(true, 0, 0, dst), 0xC7, modrm(3, 0, dst)]);
            self.bytes(&(value as i64 as i32).to_le_bytes());
        } else {
            self.bytes(&[rex(true, 0, 0, dst), 0xB8 + (dst & 7)]);
            self.bytes(&value.to_le_bytes());
        }
    }

    /// `[r12 + disp32]` as the memory operand of `opcode` with `reg`.
    fn cells(&mut self, opcode: u8, reg: u8, disp: u32) {
        self.bytes(&[rex(true, reg, 0, R12), opcode, modrm(2, reg, 4), 0x24]);
        self.bytes(&disp.to_le_bytes());
    }

    fn setcc(&mut self, cc: u8, dst: u8) {
        // A REX prefix, even an empty one, names the low byte of every
        // register rather than ah..bh.
        self.bytes(&[rex(false, 0, 0, dst), 0x0F, 0x90 + cc, modrm(3, 0, dst)]);
    }

    /// `dst = zero-extended low byte of dst`.
    fn movzx8(&mut self, dst: u8) {
        self.bytes(&[rex(false, dst, 0, dst), 0x0F, 0xB6, modrm(3, dst, dst)]);
    }

    fn movq_to_xmm(&mut self, xmm: u8, src: u8) {
        self.bytes(&[0x66, rex(true, xmm, 0, src), 0x0F, 0x6E, modrm(3, xmm, src)]);
    }

    fn movq_from_xmm(&mut self, dst: u8, xmm: u8) {
        self.bytes(&[0x66, rex(true, xmm, 0, dst), 0x0F, 0x7E, modrm(3, xmm, dst)]);
    }

    fn call(&mut self, function: usize, arg: u64) {
        self.mov(ARGS[0], RBX);
        self.imm(ARGS[1], arg);
        self.bytes(&[rex(true, 0, 0, RAX), 0xB8]);
        self.bytes(&(function as u64).to_le_bytes());
        // call rax
        self.bytes(&[0xFF, 0xD0]);
    }

    fn jcc(&mut self, cc: u8, target: Target, patches: &mut Vec<Patch>) {
        self.bytes(&[0x0F, 0x80 + cc]);
        let at = self.rel32();
        patches.push(Patch { at, target });
    }

    fn jmp(&mut self, target: Target, patches: &mut Vec<Patch>) {
        self.bytes(&[0xE9]);
        let at = self.rel32();
        patches.push(Patch { at, target });
    }

    fn test(&mut self, register: u8) {
        self.rr(0x85, register, register);
    }

    fn kernel(&mut self, function: &Function) -> JitResult<()> {
        let begin = self.code.len();
        let mut patches = Vec::new();
        // Prologue.
        self.bytes(&[0x53, 0x41, 0x54, 0x48, 0x83, 0xEC, FRAME_BYTES]);
        debug_assert_eq!(self.code.len() - begin, usize::from(PROLOGUE_BYTES));
        self.mov(RBX, ARGS[0]);
        self.mov(R12, ARGS[1]);
        // mov eax, entry
        let entry = ARGS[2];
        if entry >= 8 {
            self.bytes(&[rex(false, entry, 0, RAX)]);
        }
        self.bytes(&[0x89, modrm(3, entry, RAX)]);
        let count = u32::try_from(function.entries.len()).map_err(|_| encoding("entry count"))?;
        // cmp eax, count; jae trap
        self.bytes(&[0x3D]);
        self.bytes(&count.to_le_bytes());
        self.jcc(CC_AE, Target::Trap, &mut patches);
        // lea rcx, [rip + table]
        self.bytes(&[0x48, 0x8D, 0x0D]);
        let table_at = self.rel32();
        // movsxd rax, dword [rcx + rax*4]; add rax, rcx; jmp rax
        self.bytes(&[0x48, 0x63, 0x04, 0x81]);
        self.rr(0x01, RAX, RCX);
        self.bytes(&[0xFF, 0xE0]);

        let mut placed = vec![None; function.blocks.len()];
        for (index, block) in function.blocks.iter().enumerate() {
            placed[index] = Some(self.code.len());
            for op in &block.ops {
                self.op(op, &mut patches);
            }
            let next = (index + 1) as Label;
            match block.terminator {
                Terminator::Jump(target) => {
                    if target != next {
                        self.jmp(Target::Block(target), &mut patches);
                    }
                }
                Terminator::Branch {
                    cond,
                    nonzero,
                    zero,
                } => {
                    self.test(reg(cond));
                    self.jcc(CC_NE, Target::Block(nonzero), &mut patches);
                    if zero != next {
                        self.jmp(Target::Block(zero), &mut patches);
                    }
                }
                Terminator::Exit(status) => {
                    self.imm(RAX, status);
                    self.jmp(Target::Epilogue, &mut patches);
                }
                Terminator::ExitT0 => self.jmp(Target::Epilogue, &mut patches),
            }
        }
        let epilogue = self.code.len();
        self.bytes(&[0x48, 0x83, 0xC4, FRAME_BYTES, 0x41, 0x5C, 0x5B, 0xC3]);
        let trap = self.code.len();
        // ud2
        self.bytes(&[0x0F, 0x0B]);
        while self.code.len() % 4 != 0 {
            // int3 padding
            self.bytes(&[0xCC]);
        }
        let table = self.code.len();
        for entry in &function.entries {
            let target = placed
                .get(*entry as usize)
                .copied()
                .flatten()
                .ok_or_else(|| encoding("an entry names no block"))?;
            let relative = i32::try_from(target as i64 - table as i64)
                .map_err(|_| encoding("an entry is out of reach of its table"))?;
            self.bytes(&relative.to_le_bytes());
        }
        let place = |at: usize, target: usize| -> JitResult<[u8; 4]> {
            let relative = target as i64 - (at as i64 + 4);
            i32::try_from(relative)
                .map(i32::to_le_bytes)
                .map_err(|_| encoding("a branch is out of rel32 reach"))
        };
        let bytes = place(table_at, table)?;
        self.code[table_at..table_at + 4].copy_from_slice(&bytes);
        for patch in patches {
            let target = match patch.target {
                Target::Block(label) => placed
                    .get(label as usize)
                    .copied()
                    .flatten()
                    .ok_or_else(|| encoding("a branch names no block"))?,
                Target::Epilogue => epilogue,
                Target::Trap => trap,
            };
            let bytes = place(patch.at, target)?;
            self.code[patch.at..patch.at + 4].copy_from_slice(&bytes);
        }
        Ok(())
    }

    fn op(&mut self, op: &Op, patches: &mut Vec<Patch>) {
        match *op {
            Op::Load { dst, cell, half } => self.cells(0x8B, reg(dst), cell_offset(cell, half)),
            Op::Store { cell, half, src } => self.cells(0x89, reg(src), cell_offset(cell, half)),
            Op::Imm { dst, value } => self.imm(reg(dst), value),
            Op::Mov { dst, src } => self.mov(reg(dst), reg(src)),
            Op::Bin { op, dst, a, b } => self.bin(op, reg(dst), reg(a), reg(b)),
            Op::Not { dst, a } => {
                self.mov(reg(dst), reg(a));
                self.bytes(&[rex(true, 0, 0, reg(dst)), 0xF7, modrm(3, 2, reg(dst))]);
            }
            Op::Shift { op, dst, a, count } => {
                self.mov(RCX, reg(count));
                self.mov(reg(dst), reg(a));
                self.bytes(&[
                    rex(true, 0, 0, reg(dst)),
                    0xD3,
                    modrm(3, shift_ext(op), reg(dst)),
                ]);
            }
            Op::ShiftImm { op, dst, a, amount } => {
                self.mov(reg(dst), reg(a));
                self.bytes(&[
                    rex(true, 0, 0, reg(dst)),
                    0xC1,
                    modrm(3, shift_ext(op), reg(dst)),
                    amount,
                ]);
            }
            Op::Cmp { op, dst, a, b } => {
                // cmp a, b
                self.rr(0x39, reg(a), reg(b));
                let cc = match op {
                    CmpOp::Eq => CC_E,
                    CmpOp::Ne => CC_NE,
                    CmpOp::LtU => CC_B,
                    CmpOp::LeU => CC_BE,
                    CmpOp::LtS => CC_L,
                    CmpOp::LeS => CC_LE,
                };
                self.setcc(cc, reg(dst));
                self.movzx8(reg(dst));
            }
            Op::Float { op, dst, a, b } => {
                self.movq_to_xmm(0, reg(a));
                self.movq_to_xmm(1, reg(b));
                let opcode = match op {
                    FloatOp::Add => 0x58,
                    FloatOp::Mul => 0x59,
                    FloatOp::Sub => 0x5C,
                    FloatOp::Div => 0x5E,
                };
                // op xmm0, xmm1
                self.bytes(&[0xF2, 0x0F, opcode, modrm(3, 0, 1)]);
                self.movq_from_xmm(reg(dst), 0);
            }
            Op::FloatCmp { op, dst, a, b } => {
                self.movq_to_xmm(0, reg(a));
                self.movq_to_xmm(1, reg(b));
                let d = reg(dst);
                match op {
                    // a < b is b above a; unordered sets CF and ZF.
                    FloatCmp::Lt | FloatCmp::Le => {
                        self.bytes(&[0x66, 0x0F, 0x2E, modrm(3, 1, 0)]);
                        self.setcc(if op == FloatCmp::Lt { CC_A } else { CC_AE }, d);
                    }
                    FloatCmp::Eq => {
                        self.bytes(&[0x66, 0x0F, 0x2E, modrm(3, 0, 1)]);
                        self.setcc(CC_E, d);
                        self.setcc(CC_NP, RCX);
                        // and d8, cl
                        self.bytes(&[rex(false, RCX, 0, d), 0x20, modrm(3, RCX, d)]);
                    }
                    FloatCmp::Ne => {
                        self.bytes(&[0x66, 0x0F, 0x2E, modrm(3, 0, 1)]);
                        self.setcc(CC_NE, d);
                        self.setcc(CC_P, RCX);
                        // or d8, cl
                        self.bytes(&[rex(false, RCX, 0, d), 0x08, modrm(3, RCX, d)]);
                    }
                }
                self.movzx8(d);
            }
            Op::Call { function, arg } => self.call(function, arg),
            Op::ExitIfNonZero => {
                self.test(RAX);
                self.jcc(CC_NE, Target::Epilogue, patches);
            }
            Op::Poll { function, block } => {
                // sub qword [rbx], 1
                self.bytes(&[0x48, 0x83, 0x2B, 0x01]);
                self.bytes(&[0x0F, 0x80 + CC_NE]);
                let skip = self.rel32();
                self.call(function, block);
                self.test(RAX);
                self.jcc(CC_NE, Target::Epilogue, patches);
                let relative = (self.code.len() - (skip + 4)) as i32;
                self.code[skip..skip + 4].copy_from_slice(&relative.to_le_bytes());
            }
        }
    }

    fn bin(&mut self, op: BinOp, d: u8, a: u8, b: u8) {
        let commutative = op != BinOp::Sub;
        let src = if d == a {
            b
        } else if d == b && commutative {
            a
        } else if d == b {
            self.mov(RCX, b);
            self.mov(d, a);
            RCX
        } else {
            self.mov(d, a);
            b
        };
        match op {
            BinOp::Add => self.rr(0x01, d, src),
            BinOp::Sub => self.rr(0x29, d, src),
            BinOp::And => self.rr(0x21, d, src),
            BinOp::Or => self.rr(0x09, d, src),
            BinOp::Xor => self.rr(0x31, d, src),
            // imul d, src
            BinOp::Mul => self.bytes(&[rex(true, d, 0, src), 0x0F, 0xAF, modrm(3, d, src)]),
        }
    }
}

const fn shift_ext(op: ShiftOp) -> u8 {
    match op {
        ShiftOp::Shl => 4,
        ShiftOp::Shr => 5,
        ShiftOp::Sar => 7,
    }
}
