//! Fixed unpacked arrays are already flat in signal storage and activation
//! frames. A single bounded SSA loop scans them regardless of rank or length.
use super::*;

impl ProcessLowerer<'_> {
    pub(super) fn array_membership(
        &mut self,
        block: BlockId,
        shape: Shape,
        selector: ValueId,
        label: &Expression,
    ) -> Option<ValueId> {
        let Expression::Identifier(id) = label else {
            return None;
        };
        let name = &id.name;
        let local = self.frame_array(name);
        let (first, count, signed, real) = if let Some(local) = local {
            let array = self.locals[usize::from(local)].frame_array.as_ref()?;
            (
                array.bounds.msb.min(array.bounds.lsb),
                array.layout.len() as u32,
                self.local_signed(local),
                self.local_is_real(local),
            )
        } else {
            let array = self.digital_array(name)?;
            (
                array.lower,
                array.len,
                self.signed_signal(array.base),
                self.real_signal(array.base),
            )
        };
        // Every supported layout has at least one cell and checked i64 bounds.
        let last = first.checked_add(i64::from(count) - 1)?;
        let index_ty = CfgValueType::FourState { width: 64 };
        let mut index_constant = |value| {
            self.builder.push_leaf(
                index_ty,
                CfgValueKind::FourStateConstant(FourStateValue::from_u64(64, value)),
            )
        };
        let first = index_constant(first as u64);
        let last = index_constant(last as u64);
        let one = index_constant(1);
        let zero = self.builder.push_leaf(
            BIT,
            CfgValueKind::FourStateConstant(FourStateValue::zero(1)),
        );
        let head = self.builder.create_block();
        let exit = self.builder.create_block();
        self.builder.set_terminator(
            block,
            CfgTerminator::Jump {
                target: head,
                args: vec![],
            },
        );
        let index = self.builder.carry_value(first, block, head);
        let collected = self.builder.carry_value(zero, block, head);
        let item = if let Some(local) = local {
            self.read_frame_array(head, local, index, true)
        } else {
            self.digital_array_read_value(head, name, index, true)
        };
        let item = if shape.short && !real {
            // A flattened array contributes the same values as its individual
            // elements (11.4.13), including integer-to-shortreal rounding.
            let bits = shortreal_to_bits(self, head, item, Some(signed));
            bits_to_shortreal(self, head, bits)
        } else if shape.real && !real {
            self.builder.push(
                head,
                CfgValueType::Real,
                CfgValueKind::DigitalIntegerToReal {
                    input: item,
                    signed,
                },
            )
        } else if !real {
            self.resize(head, item, shape.width, shape.signed)
        } else {
            item
        };
        let hit = member(self, head, shape, selector, label, |_, _| item);
        // Do not stop at X. A later known hit makes the entire result true.
        let accumulated = self.builder.push(
            head,
            BIT,
            CfgValueKind::DigitalLogical {
                op: LogicalOp::Or,
                left: collected,
                right: hit,
            },
        );
        let done = self.builder.push(
            head,
            BIT,
            CfgValueKind::DigitalEquality {
                left: index,
                right: last,
                signed: true,
                negate: false,
            },
        );
        let stop = self.builder.push(
            head,
            BIT,
            CfgValueKind::DigitalLogical {
                op: LogicalOp::Or,
                left: done,
                right: accumulated,
            },
        );
        let next = self.builder.push(
            head,
            index_ty,
            CfgValueKind::DigitalArithmetic {
                op: ArithmeticOp::Add,
                left: index,
                right: one,
                signed: false,
            },
        );
        self.builder.set_terminator(
            head,
            CfgTerminator::Branch {
                condition: stop,
                then_target: exit,
                then_args: Vec::new(),
                else_target: head,
                else_args: vec![next, accumulated],
            },
        );
        self.builder.seal_block(head);
        self.builder.seal_block(exit);
        self.builder.continue_at(block, exit);
        Some(accumulated)
    }
}
