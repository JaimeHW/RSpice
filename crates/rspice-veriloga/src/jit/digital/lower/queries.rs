//! Packed bit predicates use the A and B planes directly. Wide inputs
//! and variable sets of control bits share the DigitalPure kernel helper.
use super::*;
use digital_value::BitQuery;

impl Lowering<'_> {
    pub(super) fn bit_query(&mut self, id: ValueId, query: BitQuery, args: &[ValueId]) -> bool {
        let [input] = *args else {
            return false;
        };
        if self.narrow(input).is_none()
            || !self.narrow_result(id, query.width())
            || query == BitQuery::CountBits
        {
            return false;
        }
        self.load(T1, input, Half::B);
        if query == BitQuery::IsUnknown {
            self.imm(T2, 0);
            self.op(Op::Cmp {
                op: CmpOp::Ne,
                dst: T0,
                a: T1,
                b: T2,
            });
        } else {
            self.load(T0, input, Half::A);
            self.op(Op::Not { dst: T1, a: T1 });
            self.bin(BinOp::And, T0, T0, T1);
            if query == BitQuery::CountOnes {
                self.count_ones();
            } else {
                // Clear exactly the least significant one. No remaining
                // bits means zero or one was set before the subtraction.
                self.imm(T2, 1);
                self.bin(BinOp::Sub, T1, T0, T2);
                self.bin(BinOp::And, T1, T1, T0);
                self.imm(T2, 0);
                self.op(Op::Cmp {
                    op: CmpOp::Eq,
                    dst: T1,
                    a: T1,
                    b: T2,
                });
                if query == BitQuery::OneHot {
                    self.op(Op::Cmp {
                        op: CmpOp::Ne,
                        dst: T0,
                        a: T0,
                        b: T2,
                    });
                    self.bin(BinOp::And, T1, T1, T0);
                }
                self.store_known(id, T1, T2);
                return true;
            }
        }
        self.store_known(id, T0, T1);
        true
    }

    pub(super) fn reduction(
        &mut self,
        id: ValueId,
        kind: &CfgValueKind,
        op: BitwiseOp,
        args: &[ValueId],
    ) -> bool {
        let [input] = *args else {
            return false;
        };
        let Some(width) = self.narrow(input) else {
            return false;
        };
        if !self.narrow_result(id, 1) {
            return false;
        }
        let (unknown, known) = self.guard_known(&[input]);
        let join = self.label();
        self.slow(id, kind, unknown, join);
        self.start(known);
        self.load(T0, input, Half::A);
        match op {
            BitwiseOp::And | BitwiseOp::Or => {
                let all = op == BitwiseOp::And;
                self.imm(T1, if all { mask(width) } else { 0 });
                self.op(Op::Cmp {
                    op: if all { CmpOp::Eq } else { CmpOp::Ne },
                    dst: T0,
                    a: T0,
                    b: T1,
                });
            }
            BitwiseOp::Xor | BitwiseOp::Xnor => {
                self.count_ones();
                if op == BitwiseOp::Xnor {
                    self.op(Op::Not { dst: T0, a: T0 });
                }
                self.mask(T0, T1, 1);
            }
        }
        self.store_known(id, T0, T1);
        self.end(Terminator::Jump(join));
        self.start(join);
        true
    }

    /// Portable SWAR popcount. Add pairs, nibbles, then bytes and
    /// horizontally sum by multiplication. No CPU-feature requirement.
    fn count_ones(&mut self) {
        self.op(Op::ShiftImm {
            op: LirShift::Shr,
            dst: T1,
            a: T0,
            amount: 1,
        });
        self.imm(T2, 0x5555_5555_5555_5555);
        self.bin(BinOp::And, T1, T1, T2);
        self.bin(BinOp::Sub, T0, T0, T1);
        self.op(Op::ShiftImm {
            op: LirShift::Shr,
            dst: T1,
            a: T0,
            amount: 2,
        });
        self.imm(T2, 0x3333_3333_3333_3333);
        self.bin(BinOp::And, T1, T1, T2);
        self.bin(BinOp::And, T0, T0, T2);
        self.bin(BinOp::Add, T0, T0, T1);
        self.op(Op::ShiftImm {
            op: LirShift::Shr,
            dst: T1,
            a: T0,
            amount: 4,
        });
        self.bin(BinOp::Add, T0, T0, T1);
        self.imm(T2, 0x0f0f_0f0f_0f0f_0f0f);
        self.bin(BinOp::And, T0, T0, T2);
        self.imm(T2, 0x0101_0101_0101_0101);
        self.bin(BinOp::Mul, T0, T0, T2);
        self.op(Op::ShiftImm {
            op: LirShift::Shr,
            dst: T0,
            a: T0,
            amount: 56,
        });
    }
}
