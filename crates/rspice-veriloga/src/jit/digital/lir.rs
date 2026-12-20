//! The machine-neutral form of one compiled digital function.
//!
//! A small register machine that every backend translates instruction for
//! instruction: six 64-bit temporaries, the function's value cells addressed
//! off a frame base, integer and binary64 arithmetic, compares, branches, and
//! calls to runtime helpers. All of IEEE 1364's semantics are decided by the
//! lowering in [`super::lower`]; a backend only encodes what it is given, so
//! x64, AArch64 and WebAssembly cannot disagree about a value.
//!
//! Conventions every backend honours:
//! - a temporary keeps its value across ops, jumps and branches, and loses it
//!   across a [`Op::Call`] or [`Op::Poll`], which clobber all six;
//! - [`Op::Call`] passes the kernel context and one 64-bit immediate and
//!   leaves the helper's status in [`Reg::T0`];
//! - a shift count is in `0..=63`; the lowering branches before a shift that
//!   could be wider.

/// A block of this function, by index.
pub(crate) type Label = u32;

/// One of the six temporaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reg {
    T0,
    T1,
    T2,
    T3,
    T4,
    T5,
}

/// Which 64-bit plane of a 16-byte value cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Half {
    /// `aval`, or the whole of an integer or a real.
    A,
    /// `bval`: set for exactly the `x` and `z` bits.
    B,
}

impl Half {
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) const fn offset(self) -> u32 {
        match self {
            Self::A => 0,
            Self::B => 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinOp {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShiftOp {
    Shl,
    /// Logical right shift.
    Shr,
    /// Arithmetic right shift.
    Sar,
}

/// An integer comparison producing 0 or 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CmpOp {
    Eq,
    Ne,
    LtU,
    LeU,
    LtS,
    LeS,
}

/// Binary64 arithmetic on bit patterns held in temporaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
}

/// A binary64 comparison producing 0 or 1. Every comparison with a NaN is
/// false except `Ne`, which is true (IEEE 754, and Rust's `<`, `<=`, `==`,
/// `!=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FloatCmp {
    Lt,
    Le,
    Eq,
    Ne,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Op {
    /// `dst = cells[cell].half`.
    Load {
        dst: Reg,
        cell: u32,
        half: Half,
    },
    /// `cells[cell].half = src`.
    Store {
        cell: u32,
        half: Half,
        src: Reg,
    },
    Imm {
        dst: Reg,
        value: u64,
    },
    Mov {
        dst: Reg,
        src: Reg,
    },
    Bin {
        op: BinOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Not {
        dst: Reg,
        a: Reg,
    },
    /// `dst = a <op> count`, the count a temporary in `0..=63`.
    Shift {
        op: ShiftOp,
        dst: Reg,
        a: Reg,
        count: Reg,
    },
    /// `dst = a <op> amount`, `amount` in `1..=63`.
    ShiftImm {
        op: ShiftOp,
        dst: Reg,
        a: Reg,
        amount: u8,
    },
    Cmp {
        op: CmpOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Float {
        op: FloatOp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    FloatCmp {
        op: FloatCmp,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// `T0 = function(context, arg)`. Clobbers every temporary.
    Call {
        function: usize,
        arg: u64,
    },
    /// Return `T0` to the driver when it is not zero.
    ExitIfNonZero,
    /// One block entered: count it, and every so often call `function(context,
    /// block)`, returning its status when that is not zero. Clobbers every
    /// temporary.
    Poll {
        function: usize,
        block: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Terminator {
    Jump(Label),
    Branch {
        cond: Reg,
        nonzero: Label,
        zero: Label,
    },
    /// Return this status to the driver.
    Exit(u64),
    /// Return `T0` to the driver.
    ExitT0,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) ops: Vec<Op>,
    pub(crate) terminator: Terminator,
}

/// One kernel: `kernel(context, cells, entry) -> status`, starting at
/// `blocks[entries[entry]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Function {
    pub(crate) blocks: Vec<Block>,
    pub(crate) entries: Vec<Label>,
}

/// Bytes between two cells.
// Read by the emitters, which a host build without the native JIT has none of.
#[cfg_attr(not(feature = "native"), allow(dead_code))]
pub(crate) const CELL_BYTES: u32 = 16;

/// Byte offset of `cell.half` from the frame base.
#[cfg_attr(not(feature = "native"), allow(dead_code))]
pub(crate) const fn cell_offset(cell: u32, half: Half) -> u32 {
    cell * CELL_BYTES + half.offset()
}
