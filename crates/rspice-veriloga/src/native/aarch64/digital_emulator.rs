//! An interpreter of the A64 words the digital backend emits, for hosts that
//! cannot execute them.
//!
//! It decodes each word independently of the encoder, by the architecture's
//! field layouts, and executes it against real memory: a kernel's cells and
//! context are the ones the driver passed, and `blr` calls the real helper
//! at its native address. So the differential oracle can run AArch64
//! kernels through the real driver on an x86-64 machine. A word outside the
//! subset, or a trap, panics. After every helper call the caller-saved
//! registers are filled with a poison pattern, so a kernel that relied on a
//! temporary across a call would compute garbage here as it could on
//! hardware.
//!
//! Never shipped: the oracle's test configurations and unit tests only.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use super::digital::EncodedKernels;
use crate::jit::digital::runtime::Cell;

/// What `ret` to this address means: back to the host.
const RETURN_TO_HOST: u64 = 0x0DEC_0DE0_0000_0000;
/// What a helper call leaves in a caller-saved register.
const POISON: u64 = 0xBAD0_BAD0_BAD0_BAD0;

/// Instructions executed by every emulated kernel since the process started.
pub(crate) static EXECUTED: AtomicU64 = AtomicU64::new(0);

/// Encoded kernels, run by interpretation.
pub(crate) struct EmulatedKernels {
    words: Vec<u32>,
    /// Where each kernel starts, in words.
    starts: Vec<usize>,
}

impl EmulatedKernels {
    pub(crate) fn new(encoded: EncodedKernels) -> Self {
        let words = encoded
            .code
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .collect();
        Self {
            words,
            starts: encoded.starts.iter().map(|start| start / 4).collect(),
        }
    }

    /// Run kernel `index` as `kernel(context, cells, entry)`.
    ///
    /// # Safety
    /// As calling the kernel natively: `context` and `cells` are what the
    /// kernel was compiled to read, and every helper address it calls is a
    /// live `extern "C" fn(*mut c_void, u64) -> u64`.
    pub(crate) unsafe fn run(
        &self,
        index: usize,
        context: *mut c_void,
        cells: *mut Cell,
        entry: u32,
    ) -> u64 {
        let mut machine = Machine {
            x: [0; 31],
            sp: 0,
            d: [0; 32],
            n: false,
            z: false,
            c: false,
            v: false,
            stack: [0; 32],
        };
        machine.sp = machine.stack.as_mut_ptr() as u64 + (machine.stack.len() as u64) * 8;
        machine.x[0] = context as u64;
        machine.x[1] = cells as u64;
        machine.x[2] = u64::from(entry);
        machine.x[30] = RETURN_TO_HOST;
        let base = self.words.as_ptr() as u64;
        let mut pc = self.starts[index];
        let mut executed = 0u64;
        loop {
            let word = self.words[pc];
            executed += 1;
            // Safety: the caller's contract, for each load, store and call.
            match unsafe { machine.step(word, base, pc) } {
                Next::Advance => pc += 1,
                Next::Goto(target) => {
                    let offset = target.wrapping_sub(base);
                    assert!(
                        offset % 4 == 0 && ((offset / 4) as usize) < self.words.len(),
                        "an emulated branch leaves the image: {target:#x}"
                    );
                    pc = (offset / 4) as usize;
                }
                Next::Return => {
                    EXECUTED.fetch_add(executed, Ordering::Relaxed);
                    return machine.x[0];
                }
            }
        }
    }
}

enum Next {
    Advance,
    Goto(u64),
    Return,
}

struct Machine {
    x: [u64; 31],
    sp: u64,
    d: [u64; 32],
    n: bool,
    z: bool,
    c: bool,
    v: bool,
    stack: [u64; 32],
}

const fn field(word: u32, low: u32, bits: u32) -> u32 {
    (word >> low) & ((1 << bits) - 1)
}

const fn signed(value: u32, bits: u32) -> i64 {
    ((value as i64) << (64 - bits)) >> (64 - bits)
}

impl Machine {
    /// Register `r` as a source, 31 the zero register.
    fn read(&self, r: u32) -> u64 {
        if r == 31 { 0 } else { self.x[r as usize] }
    }

    /// Register `r` as a destination, 31 the zero register.
    fn write(&mut self, r: u32, value: u64) {
        if r != 31 {
            self.x[r as usize] = value;
        }
    }

    /// Register `r` where 31 is the stack pointer.
    fn read_sp(&self, r: u32) -> u64 {
        if r == 31 { self.sp } else { self.x[r as usize] }
    }

    fn write_sp(&mut self, r: u32, value: u64) {
        if r == 31 {
            self.sp = value;
        } else {
            self.x[r as usize] = value;
        }
    }

    fn subtract_with_flags(&mut self, a: u64, b: u64, wide: bool) -> u64 {
        if wide {
            let result = a.wrapping_sub(b);
            self.n = (result as i64) < 0;
            self.z = result == 0;
            self.c = a >= b;
            self.v = ((a ^ b) & (a ^ result)) >> 63 != 0;
            result
        } else {
            let (a, b) = (a as u32, b as u32);
            let result = a.wrapping_sub(b);
            self.n = (result as i32) < 0;
            self.z = result == 0;
            self.c = a >= b;
            self.v = ((a ^ b) & (a ^ result)) >> 31 != 0;
            u64::from(result)
        }
    }

    fn holds(&self, cond: u32) -> bool {
        let base = match cond >> 1 {
            0 => self.z,
            1 => self.c,
            2 => self.n,
            3 => self.v,
            4 => self.c && !self.z,
            5 => self.n == self.v,
            6 => self.n == self.v && !self.z,
            _ => true,
        };
        if cond & 1 == 1 && cond != 0xF {
            !base
        } else {
            base
        }
    }

    fn call_helper(&mut self, target: u64, return_address: u64) {
        // Safety: the caller's contract names every `blr` target a helper.
        let helper = unsafe {
            std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void, u64) -> u64>(
                target as usize,
            )
        };
        let status = unsafe { helper(self.x[0] as *mut c_void, self.x[1]) };
        for register in 1..=17 {
            self.x[register] = POISON;
        }
        self.d[0] = POISON;
        self.d[1] = POISON;
        self.x[0] = status;
        self.x[30] = return_address;
    }

    /// Execute `word`, at word `pc` of the image at `base`.
    ///
    /// # Safety
    /// Every address a load, store or call names is live, as in
    /// [`EmulatedKernels::run`].
    unsafe fn step(&mut self, word: u32, base: u64, pc: usize) -> Next {
        let here = base + pc as u64 * 4;
        let rd = field(word, 0, 5);
        let rn = field(word, 5, 5);
        let rm = field(word, 16, 5);
        let load = |address: u64| unsafe { (address as *const u64).read_unaligned() };
        let store = |address: u64, value: u64| unsafe {
            (address as *mut u64).write_unaligned(value);
        };
        match word {
            // nop, bti c, bti j
            0xD503_201F | 0xD503_245F | 0xD503_249F => {}
            0x0000_0000 => panic!("an emulated digital kernel reached its trap"),
            _ if word & 0xFFC0_0000 == 0xA980_0000 => {
                // stp xt, xt2, [xn, #imm]!
                let address = self
                    .read_sp(rn)
                    .wrapping_add_signed(signed(field(word, 15, 7), 7) * 8);
                store(address, self.read(rd));
                store(address + 8, self.read(field(word, 10, 5)));
                self.write_sp(rn, address);
            }
            _ if word & 0xFFC0_0000 == 0xA8C0_0000 => {
                // ldp xt, xt2, [xn], #imm
                let address = self.read_sp(rn);
                let (first, second) = (load(address), load(address + 8));
                self.write(rd, first);
                self.write(field(word, 10, 5), second);
                self.write_sp(
                    rn,
                    address.wrapping_add_signed(signed(field(word, 15, 7), 7) * 8),
                );
            }
            _ if word & 0xFF80_0000 == 0x9100_0000 => {
                // add xd|sp, xn|sp, #imm{, lsl #12}
                let shift = if field(word, 22, 1) == 1 { 12 } else { 0 };
                let value = self
                    .read_sp(rn)
                    .wrapping_add(u64::from(field(word, 10, 12)) << shift);
                self.write_sp(rd, value);
            }
            _ if word & 0xFF80_0000 == 0xF100_0000 || word & 0xFF80_0000 == 0x7100_0000 => {
                // subs xd, xn|sp, #imm (64- and 32-bit)
                assert_eq!(field(word, 22, 1), 0, "shifted subs immediate");
                let wide = word >> 31 == 1;
                let result = self.subtract_with_flags(
                    self.read_sp(rn),
                    u64::from(field(word, 10, 12)),
                    wide,
                );
                self.write(rd, result);
            }
            _ if word & 0xFFE0_FC00 == 0xEB00_0000 || word & 0xFFE0_FC00 == 0x6B00_0000 => {
                // subs xd, xn, xm (64- and 32-bit, unshifted)
                let wide = word >> 31 == 1;
                let result = self.subtract_with_flags(self.read(rn), self.read(rm), wide);
                self.write(rd, result);
            }
            _ if word & 0xFF20_FC00 == 0xAA00_0000
                || word & 0xFF20_FC00 == 0xAA20_0000
                || word & 0xFF20_FC00 == 0x8B00_0000
                || word & 0xFF20_FC00 == 0xCB00_0000
                || word & 0xFF20_FC00 == 0x8A00_0000
                || word & 0xFF20_FC00 == 0xCA00_0000 =>
            {
                assert_eq!(field(word, 22, 2), 0, "shifted register operand");
                let (a, b) = (self.read(rn), self.read(rm));
                let value = match word & 0xFF20_0000 {
                    0xAA00_0000 => a | b,
                    0xAA20_0000 => a | !b,
                    0x8B00_0000 => a.wrapping_add(b),
                    0xCB00_0000 => a.wrapping_sub(b),
                    0x8A00_0000 => a & b,
                    _ => a ^ b,
                };
                self.write(rd, value);
            }
            _ if word & 0xFFE0_8000 == 0x9B00_0000 => {
                // madd xd, xn, xm, xa
                let value = self
                    .read(field(word, 10, 5))
                    .wrapping_add(self.read(rn).wrapping_mul(self.read(rm)));
                self.write(rd, value);
            }
            _ if word & 0xFFE0_F000 == 0x9AC0_2000 => {
                // lslv, lsrv, asrv, rorv
                let (value, count) = (self.read(rn), (self.read(rm) & 63) as u32);
                let result = match field(word, 10, 2) {
                    0 => value << count,
                    1 => value >> count,
                    2 => ((value as i64) >> count) as u64,
                    _ => value.rotate_right(count),
                };
                self.write(rd, result);
            }
            _ if word & 0xFFC0_0000 == 0xD340_0000 || word & 0xFFC0_0000 == 0x9340_0000 => {
                // ubfm / sbfm
                let sign = word & 0xFFC0_0000 == 0x9340_0000;
                let (immr, imms) = (field(word, 16, 6), field(word, 10, 6));
                let value = self.read(rn);
                let mask = |width: u32| {
                    if width >= 64 {
                        u64::MAX
                    } else {
                        (1u64 << width) - 1
                    }
                };
                let extend = |value: u64, width: u32| {
                    if sign && width < 64 {
                        (((value << (64 - width)) as i64) >> (64 - width)) as u64
                    } else {
                        value
                    }
                };
                let result = if imms >= immr {
                    let width = imms - immr + 1;
                    extend((value >> immr) & mask(width), width)
                } else {
                    let width = imms + 1;
                    let shift = 64 - immr;
                    extend((value & mask(width)) << shift, shift + width)
                };
                self.write(rd, result);
            }
            _ if word & 0xFF80_0000 == 0xD280_0000
                || word & 0xFF80_0000 == 0x9280_0000
                || word & 0xFF80_0000 == 0xF280_0000
                || word & 0xFF80_0000 == 0x5280_0000
                || word & 0xFF80_0000 == 0x7280_0000 =>
            {
                // movz, movn, movk (64- and 32-bit)
                let shift = field(word, 21, 2) * 16;
                let immediate = u64::from(field(word, 5, 16)) << shift;
                let wide = word >> 31 == 1;
                assert!(wide || shift < 32, "a 32-bit move past bit 31");
                let value = match field(word, 29, 2) {
                    0 => !immediate,
                    2 => immediate,
                    3 => (self.read(rd) & !(0xFFFF << shift)) | immediate,
                    _ => panic!("an emulated word outside the subset: {word:#010x}"),
                };
                self.write(rd, if wide { value } else { value & 0xFFFF_FFFF });
            }
            _ if word & 0xFFE0_0C00 == 0x9A80_0400 => {
                // csinc xd, xn, xm, cond
                let value = if self.holds(field(word, 12, 4)) {
                    self.read(rn)
                } else {
                    self.read(rm).wrapping_add(1)
                };
                self.write(rd, value);
            }
            _ if word & 0xFFFF_FC00 == 0x9E67_0000 => self.d[rd as usize] = self.read(rn),
            _ if word & 0xFFFF_FC00 == 0x9E66_0000 => self.write(rd, self.d[rn as usize]),
            _ if word & 0xFFE0_CC00 == 0x1E60_0800 => {
                // fmul, fdiv, fadd, fsub (double)
                let a = f64::from_bits(self.d[rn as usize]);
                let b = f64::from_bits(self.d[rm as usize]);
                let value = match field(word, 12, 2) {
                    0 => a * b,
                    1 => a / b,
                    2 => a + b,
                    _ => a - b,
                };
                self.d[rd as usize] = value.to_bits();
            }
            _ if word & 0xFFE0_FC1F == 0x1E60_2000 => {
                // fcmp dn, dm
                let a = f64::from_bits(self.d[rn as usize]);
                let b = f64::from_bits(self.d[rm as usize]);
                (self.n, self.z, self.c, self.v) = match a.partial_cmp(&b) {
                    None => (false, false, true, true),
                    Some(std::cmp::Ordering::Equal) => (false, true, true, false),
                    Some(std::cmp::Ordering::Less) => (true, false, false, false),
                    Some(std::cmp::Ordering::Greater) => (false, false, true, false),
                };
            }
            _ if word & 0xFFC0_0000 == 0xF940_0000 => {
                // ldr xt, [xn|sp, #imm]
                let address = self.read_sp(rn) + u64::from(field(word, 10, 12)) * 8;
                self.write(rd, load(address));
            }
            _ if word & 0xFFC0_0000 == 0xF900_0000 => {
                // str xt, [xn|sp, #imm]
                let address = self.read_sp(rn) + u64::from(field(word, 10, 12)) * 8;
                store(address, self.read(rd));
            }
            _ if word & 0xFFE0_FC00 == 0xF860_6800 => {
                // ldr xt, [xn|sp, xm]
                let address = self.read_sp(rn).wrapping_add(self.read(rm));
                self.write(rd, load(address));
            }
            _ if word & 0xFFE0_FC00 == 0xF820_6800 => {
                // str xt, [xn|sp, xm]
                let address = self.read_sp(rn).wrapping_add(self.read(rm));
                store(address, self.read(rd));
            }
            _ if word & 0xFFE0_FC00 == 0xB8A0_5800 => {
                // ldrsw xt, [xn|sp, wm, uxtw #2]
                let address = self
                    .read_sp(rn)
                    .wrapping_add((self.read(rm) & 0xFFFF_FFFF) << 2);
                let value = unsafe { (address as *const i32).read_unaligned() };
                self.write(rd, value as i64 as u64);
            }
            _ if word & 0x9F00_0000 == 0x1000_0000 => {
                // adr xd, label
                let immediate = (field(word, 5, 19) << 2) | field(word, 29, 2);
                self.write(rd, here.wrapping_add_signed(signed(immediate, 21)));
            }
            _ if word & 0xFC00_0000 == 0x1400_0000 => {
                return Next::Goto(here.wrapping_add_signed(signed(field(word, 0, 26), 26) * 4));
            }
            _ if word & 0xFF00_0010 == 0x5400_0000 => {
                if self.holds(field(word, 0, 4)) {
                    return Next::Goto(
                        here.wrapping_add_signed(signed(field(word, 5, 19), 19) * 4),
                    );
                }
            }
            _ if word & 0xFE00_0000 == 0xB400_0000 => {
                // cbz / cbnz x
                let nonzero = field(word, 24, 1) == 1;
                if (self.read(rd) != 0) == nonzero {
                    return Next::Goto(
                        here.wrapping_add_signed(signed(field(word, 5, 19), 19) * 4),
                    );
                }
            }
            _ if word & 0xFFFF_FC1F == 0xD61F_0000 => return Next::Goto(self.read(rn)),
            _ if word & 0xFFFF_FC1F == 0xD63F_0000 => {
                self.call_helper(self.read(rn), here + 4);
            }
            _ if word & 0xFFFF_FC1F == 0xD65F_0000 => {
                let target = self.read(rn);
                return if target == RETURN_TO_HOST {
                    Next::Return
                } else {
                    Next::Goto(target)
                };
            }
            _ => panic!("an emulated word outside the subset: {word:#010x}"),
        }
        Next::Advance
    }
}

/// Random LIR programs, run natively and by this emulator over the AArch64
/// backend's words, must leave identical cells, helper journals and
/// statuses. Natively is the x86-64 backend's code on an x86-64 host, and
/// the AArch64 backend's own on an AArch64 one, which also holds the
/// emulator to the hardware.
#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(crate) mod tests {
    use std::ffi::c_void;

    use crate::jit::digital::lir::{
        BinOp, Block, CmpOp, FloatCmp, FloatOp, Function, Half, Op, Reg, ShiftOp, Terminator,
    };
    use crate::jit::digital::runtime::Cell;

    /// What the test helpers see as a kernel context: the countdown a
    /// kernel decrements first, and the running frame's cells, or zero, as
    /// the real context's.
    #[repr(C)]
    #[derive(Debug, Default, Clone, PartialEq, Eq)]
    pub(crate) struct FakeContext {
        pub(crate) countdown: i64,
        pub(crate) cells: usize,
        pub(crate) journal: u64,
    }

    impl FakeContext {
        /// A context running `cells`, [`CELLS`] of them.
        pub(crate) fn new(countdown: i64, cells: &mut [Cell]) -> Self {
            assert_eq!(cells.len(), CELLS as usize, "a frame of every cell");
            Self {
                countdown,
                cells: cells.as_mut_ptr() as usize,
                journal: 1,
            }
        }

        /// What a run leaves that two runs must agree on.
        pub(crate) fn observed(&self) -> (i64, u64) {
            (self.countdown, self.journal)
        }
    }

    /// As a real helper, reads one of the running frame's cells and writes
    /// another.
    unsafe extern "C" fn helper(context: *mut c_void, arg: u64) -> u64 {
        let context = unsafe { &mut *(context as *mut FakeContext) };
        context.journal = context.journal.rotate_left(7) ^ arg;
        if context.cells != 0 {
            let cells = context.cells as *mut Cell;
            let cell = |index: u64| (index % u64::from(CELLS)) as usize;
            // Safety: the context's cells are a frame of every cell.
            let read = unsafe { *cells.add(cell(arg)) };
            context.journal ^= read.a.rotate_left(13) ^ read.b;
            let written = unsafe { &mut *cells.add(cell(arg >> 7)) };
            written.b ^= context.journal;
        }
        u64::from(arg % 11 == 0)
    }

    unsafe extern "C" fn poll(context: *mut c_void, block: u64) -> u64 {
        let context = unsafe { &mut *(context as *mut FakeContext) };
        context.journal = context.journal.rotate_left(3) ^ block ^ 0x5A5A;
        context.countdown = 2;
        u64::from(block % 13 == 12)
    }

    /// SplitMix64.
    pub(crate) struct Random(pub(crate) u64);

    impl Random {
        pub(crate) fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        pub(crate) fn below(&mut self, bound: u64) -> u64 {
            self.next() % bound
        }

        fn temp(&mut self) -> Reg {
            [Reg::T0, Reg::T1, Reg::T2, Reg::T3, Reg::T4, Reg::T5][self.below(6) as usize]
        }

        fn value(&mut self) -> u64 {
            match self.below(8) {
                0 => 0,
                1 => u64::MAX,
                2 => self.below(64),
                3 => f64::NAN.to_bits() ^ self.below(16),
                4 => (self.next() as f64 / 7.0).to_bits(),
                5 => f64::INFINITY.to_bits(),
                6 => 0xFFFF_0000_0000_0000 | self.below(1 << 16),
                _ => self.next(),
            }
        }
    }

    pub(crate) const CELLS: u32 = 2100;

    /// A program of forward branches over every op, reading only temporaries
    /// it has defined since the last call, with several entries. Cells
    /// beyond 2047 take the long cell form.
    pub(crate) fn program(random: &mut Random) -> Function {
        let count = 3 + random.below(6) as usize;
        let cell = |random: &mut Random| {
            if random.below(4) == 0 {
                CELLS - 1 - random.below(8) as u32
            } else {
                random.below(8) as u32
            }
        };
        let blocks = (0..count)
            .map(|index| {
                let mut defined = [false; 6];
                let mut ops = Vec::new();
                for _ in 0..random.below(24) {
                    let dst = random.temp();
                    let pick = |random: &mut Random, defined: &[bool; 6]| {
                        let choices: Vec<Reg> =
                            [Reg::T0, Reg::T1, Reg::T2, Reg::T3, Reg::T4, Reg::T5]
                                .into_iter()
                                .zip(defined)
                                .filter(|(_, defined)| **defined)
                                .map(|(reg, _)| reg)
                                .collect();
                        (!choices.is_empty())
                            .then(|| choices[random.below(choices.len() as u64) as usize])
                    };
                    let (a, b) = (pick(random, &defined), pick(random, &defined));
                    let op = match (random.below(15), a, b) {
                        (0, ..) => Op::Load {
                            dst,
                            cell: cell(random),
                            half: if random.below(2) == 0 {
                                Half::A
                            } else {
                                Half::B
                            },
                        },
                        (1, Some(src), _) => {
                            ops.push(Op::Store {
                                cell: cell(random),
                                half: if random.below(2) == 0 {
                                    Half::A
                                } else {
                                    Half::B
                                },
                                src,
                            });
                            continue;
                        }
                        (2, Some(src), _) => Op::Mov { dst, src },
                        (3, Some(a), Some(b)) => Op::Bin {
                            op: [
                                BinOp::Add,
                                BinOp::Sub,
                                BinOp::Mul,
                                BinOp::And,
                                BinOp::Or,
                                BinOp::Xor,
                            ][random.below(6) as usize],
                            dst,
                            a,
                            b,
                        },
                        (4, Some(a), _) => Op::Not { dst, a },
                        (5, Some(a), _) => {
                            let count = if a == dst { Reg::T0 } else { dst };
                            let count = if count == a { Reg::T1 } else { count };
                            ops.push(Op::Imm {
                                dst: count,
                                value: random.below(64),
                            });
                            defined[count as usize] = true;
                            Op::Shift {
                                op: [ShiftOp::Shl, ShiftOp::Shr, ShiftOp::Sar]
                                    [random.below(3) as usize],
                                dst,
                                a,
                                count,
                            }
                        }
                        (6, Some(a), _) => Op::ShiftImm {
                            op: [ShiftOp::Shl, ShiftOp::Shr, ShiftOp::Sar]
                                [random.below(3) as usize],
                            dst,
                            a,
                            amount: 1 + random.below(63) as u8,
                        },
                        (7, Some(a), Some(b)) => Op::Cmp {
                            op: [
                                CmpOp::Eq,
                                CmpOp::Ne,
                                CmpOp::LtU,
                                CmpOp::LeU,
                                CmpOp::LtS,
                                CmpOp::LeS,
                            ][random.below(6) as usize],
                            dst,
                            a,
                            b,
                        },
                        (8, Some(a), Some(b)) => Op::Float {
                            op: [FloatOp::Add, FloatOp::Sub, FloatOp::Mul, FloatOp::Div]
                                [random.below(4) as usize],
                            dst,
                            a,
                            b,
                        },
                        (9, Some(a), Some(b)) => Op::FloatCmp {
                            op: [FloatCmp::Lt, FloatCmp::Le, FloatCmp::Eq, FloatCmp::Ne]
                                [random.below(4) as usize],
                            dst,
                            a,
                            b,
                        },
                        (10, ..) => {
                            ops.push(Op::Call {
                                function: helper as *const () as usize,
                                arg: random.value(),
                            });
                            defined = [false; 6];
                            defined[0] = true;
                            if random.below(2) == 0 {
                                ops.push(Op::ExitIfNonZero);
                            }
                            continue;
                        }
                        (11, ..) => {
                            ops.push(Op::Poll {
                                function: poll as *const () as usize,
                                block: random.below(40),
                            });
                            defined = [false; 6];
                            continue;
                        }
                        _ => Op::Imm {
                            dst,
                            value: random.value(),
                        },
                    };
                    ops.push(op);
                    defined[dst as usize] = true;
                }
                let later = |random: &mut Random| {
                    (index + 1 + random.below((count - index) as u64) as usize).min(count - 1)
                        as u32
                };
                let terminator = if index + 1 == count {
                    if defined[0] && random.below(2) == 0 {
                        Terminator::ExitT0
                    } else {
                        Terminator::Exit(random.below(12))
                    }
                } else {
                    let cond = [Reg::T0, Reg::T1, Reg::T2, Reg::T3, Reg::T4, Reg::T5]
                        .into_iter()
                        .find(|reg| defined[*reg as usize]);
                    match (random.below(3), cond) {
                        (0, Some(cond)) => Terminator::Branch {
                            cond,
                            nonzero: later(random),
                            zero: later(random),
                        },
                        (1, _) => Terminator::Exit(random.below(12)),
                        _ => Terminator::Jump(later(random)),
                    }
                };
                Block { ops, terminator }
            })
            .collect();
        let entries = (0..1 + random.below(4))
            .map(|_| random.below(count as u64) as u32)
            .collect();
        Function { blocks, entries }
    }

    /// `function` published natively for this host, and its entry.
    pub(crate) fn native(
        function: &Function,
    ) -> (
        crate::native::runtime::ExecutableMemory,
        crate::jit::digital::runtime::KernelFn,
    ) {
        #[cfg(target_arch = "x86_64")]
        let image = crate::native::x64::digital::publish(&[function]).expect("x64 encodes");
        #[cfg(target_arch = "aarch64")]
        let image = super::super::digital::publish(&[function]).expect("a64 publishes");
        let entry = unsafe {
            std::mem::transmute::<*const u8, crate::jit::digital::runtime::KernelFn>(
                image.memory.ptr_at(image.starts[0]).unwrap(),
            )
        };
        (image.memory, entry)
    }

    pub(crate) fn initial_cells(random: &mut Random) -> Vec<Cell> {
        (0..CELLS)
            .map(|_| Cell {
                a: random.value(),
                b: random.value(),
            })
            .collect()
    }

    #[test]
    fn digital_aarch64_emulation_agrees_with_native_code_on_random_programs() {
        let mut random = Random(0xD161_7A1D);
        let mut runs = 0;
        for _ in 0..300 {
            let function = program(&mut random);
            let (_code, entry) = native(&function);
            let emulated = super::EmulatedKernels::new(
                super::super::digital::encode(&[&function]).expect("a64 encodes"),
            );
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
                let mut a64_cells = cells.clone();
                let mut a64_context = FakeContext::new(countdown, &mut a64_cells);
                let a64 = unsafe {
                    emulated.run(
                        0,
                        &mut a64_context as *mut FakeContext as *mut c_void,
                        a64_cells.as_mut_ptr(),
                        index,
                    )
                };
                assert_eq!(a64, x64, "status of entry {index} of {function:#?}");
                assert_eq!(
                    a64_context.observed(),
                    x64_context.observed(),
                    "context of entry {index} of {function:#?}"
                );
                assert!(
                    a64_cells == x64_cells,
                    "cells of entry {index} of {function:#?}"
                );
                runs += 1;
            }
        }
        eprintln!("{runs} random kernel runs agree");
    }

    #[test]
    #[should_panic(expected = "reached its trap")]
    fn digital_aarch64_emulation_traps_an_entry_past_the_table() {
        let function = Function {
            blocks: vec![Block {
                ops: vec![],
                terminator: Terminator::Exit(0),
            }],
            entries: vec![0],
        };
        let emulated = super::EmulatedKernels::new(
            super::super::digital::encode(&[&function]).expect("a64 encodes"),
        );
        let mut context = FakeContext::default();
        unsafe {
            emulated.run(
                0,
                &mut context as *mut FakeContext as *mut c_void,
                std::ptr::null_mut(),
                1,
            );
        }
    }
}
