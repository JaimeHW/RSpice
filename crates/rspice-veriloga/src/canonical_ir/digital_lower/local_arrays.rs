//! Static local arrays use the same element store and operations as module arrays.
use super::super::digital::{DigitalArray, DigitalArrayRef, DigitalLocalStorage};
use super::*;
use crate::array_values::initializer_elements;

/// Shape retained until routine storage is chosen. Static arrays become
/// digital signals once. Automatic arrays occupy contiguous activation slots.
#[derive(Clone)]
pub(super) struct RoutineArray {
    pub whole_values: bool,
    pub layout: crate::array_index::UnpackedArrayLayout,
    pub dimensions: Vec<(i64, i64)>,
    pub bounds: VectorBounds,
}

impl ProcessLowerer<'_> {
    pub(super) fn array_value_type(&self, name: &str) -> Option<crate::array_values::ArrayType> {
        use crate::array_values::{ArrayType, ElementType};
        if let Some(id) = self.frame_array(name) {
            let local = &self.locals[usize::from(id)];
            let frame = local.frame_array.as_ref()?;
            if !frame.whole_values {
                return None;
            }
            return Some(ArrayType {
                layout: frame.layout.clone(),
                element: if local.real {
                    ElementType::Real
                } else {
                    ElementType::Integral {
                        width: self.local_width(id),
                        signed: local.signed,
                    }
                },
            });
        }
        if let Some(array) = self.array_declaration(name) {
            return Some(ArrayType {
                layout: array.layout().ok()?,
                element: if self.real_signal(array.storage.base) {
                    ElementType::Real
                } else {
                    ElementType::Integral {
                        width: self.width_of(array.storage.base),
                        signed: self.signed_signal(array.storage.base),
                    }
                },
            });
        }
        self.analog_array(name)?;
        let variable = &self.analog_variables[name];
        let element = match variable.quantity {
            super::super::digital::DigitalAnalogQuantity::RealVariable => ElementType::Real,
            super::super::digital::DigitalAnalogQuantity::IntegerVariable => {
                ElementType::Integral {
                    width: 32,
                    signed: true,
                }
            }
            _ => return None,
        };
        let layout = if variable.declared_dimensions.is_empty() {
            variable.array_layout()?
        } else {
            crate::array_index::UnpackedArrayLayout::new(
                &variable.declared_dimensions,
                crate::semantic::max_array_elements(),
            )
            .ok()?
        };
        Some(ArrayType { layout, element })
    }

    pub(super) fn array_assignment(
        &mut self,
        block: BlockId,
        assign: &DigitalAssign,
    ) -> Option<Result<(Vec<DigitalLValue>, Vec<ValueId>), String>> {
        let DigitalLValue::Identifier { name, span } = &assign.target else {
            return None;
        };
        if self.array_declaration(name).is_none()
            && (self.process.is_some() || self.frame_array(name).is_none())
        {
            return None;
        }
        Some(self.lower_array_value(block, name, *span, &assign.value))
    }

    /// Reset a contiguous frame range without generating one instruction
    /// per element. Offsets address slots directly, independent of the
    /// array's signed source indices and declared dimension order.
    pub(super) fn reset_frame_slots(
        &mut self,
        block: BlockId,
        slot: u32,
        len: u32,
        value: ValueId,
        span: Span,
    ) -> BlockId {
        // Share each loop counter and branch across eight equal runs.
        // Small arrays and any remainder use direct writes. This bounds
        // generated code without charging one interpreter step per slot.
        const RUNS: u32 = 8;
        let rounds = if len < 2 * RUNS { 0 } else { len / RUNS };
        for slot in slot + rounds * RUNS..slot + len {
            self.builder.push(
                block,
                CfgValueType::Effect,
                CfgValueKind::FrameSlotWrite {
                    slot,
                    index: None,
                    value,
                },
            );
        }
        if rounds == 0 {
            return block;
        }
        let count = self.builder.push_leaf(
            CfgValueType::FourState { width: 32 },
            CfgValueKind::FourStateConstant(FourStateValue::from_u64(32, u64::from(rounds))),
        );
        self.scopes.push(Vec::new());
        let counter = self.declare_local(
            block,
            None,
            routines::RoutineShape::bits(INTEGER_BOUNDS, false, false),
            span,
            Some(count),
        );
        let body = self.builder.create_block();
        let exit = self.builder.create_block();
        self.builder.set_terminator(
            block,
            CfgTerminator::Jump {
                target: body,
                args: Vec::new(),
            },
        );
        self.decrement(body, counter);
        let offset = self.read_local(body, counter);
        let index = super::super::cfg::DigitalSlotIndex {
            value: offset,
            signed: false,
            lower: 0,
            len: rounds,
        };
        for run in 0..RUNS {
            self.builder.push(
                body,
                CfgValueType::Effect,
                CfgValueKind::FrameSlotWrite {
                    slot: slot + run * rounds,
                    index: Some(index),
                    value,
                },
            );
        }
        let condition = self.truth_value(body, offset);
        self.builder.set_terminator(
            body,
            CfgTerminator::Branch {
                condition,
                then_target: body,
                then_args: Vec::new(),
                else_target: exit,
                else_args: Vec::new(),
            },
        );
        self.builder.seal_block(body);
        self.builder.seal_block(exit);
        self.scopes.pop();
        exit
    }

    // A declaration initializer in an automatic subroutine is an assignment
    // on each invocation. Reuse the same capture-before-write path as `a=b`.
    pub(super) fn initialize_frame_array(
        &mut self,
        block: BlockId,
        name: &str,
        expression: &Expression,
    ) {
        match self.lower_array_value(block, name, expression.span(), expression) {
            Ok((targets, values)) => {
                for (target, value) in targets.iter().zip(values) {
                    self.write(block, target, value, false);
                }
            }
            Err(message) => self.error(message, expression.span()),
        }
    }

    fn lower_array_value(
        &mut self,
        block: BlockId,
        name: &str,
        span: Span,
        expression: &Expression,
    ) -> Result<(Vec<DigitalLValue>, Vec<ValueId>), String> {
        let array = self.array_value_type(name).ok_or_else(|| {
            format!(
                "whole-array assignment to `{name}` requires SystemVerilog automatic array storage"
            )
        })?;
        let values = self.array_rhs(block, name, &array, expression)?;
        let targets = (0..values.len())
            .map(|ordinal| crate::array_values::digital_target(name, &array.layout, ordinal, span))
            .collect();
        Ok((targets, values))
    }

    pub(super) fn array_rhs(
        &mut self,
        block: BlockId,
        name: &str,
        array: &crate::array_values::ArrayType,
        expression: &Expression,
    ) -> Result<Vec<ValueId>, String> {
        if matches!(expression, Expression::Conditional(_)) {
            expressions::conditional_array(self, block, name, array, expression)
        } else {
            self.array_operand(block, name, array, expression, false)
        }
    }

    pub(super) fn array_operand(
        &mut self,
        block: BlockId,
        name: &str,
        array: &crate::array_values::ArrayType,
        expression: &Expression,
        conditional: bool,
    ) -> Result<Vec<ValueId>, String> {
        use crate::array_values::{ElementType, element_read};
        let two_state = self.two_state_name(name);
        let packed = !matches!(array.element, ElementType::Integral { width: 1, .. })
            || self.array_element_size(name).packed;
        let lower = |this: &mut Self, element: &Expression| {
            match array.element {
                ElementType::Real => this.real_expression(block, element),
                ElementType::Integral { width, .. } => {
                    let value =
                        this.assigned_value(block, element, AssignmentSize { width, packed });
                    if !conditional {
                        return value;
                    }
                    // Compare the converted elements, as they would be stored.
                    let value = this.resize(block, value, width, false);
                    if two_state {
                        this.convert_two_state(block, value)
                    } else {
                        value
                    }
                }
                ElementType::String => unreachable!("digital array element type"),
            }
        };
        if let Expression::Identifier(id) = expression {
            if self.constants.parameter_array_types.is_some()
                && self.lookup_local(&id.name).is_none()
                && let Some(words) = self.constants.parameter_words(
                    &id.name,
                    &array.layout,
                    array.element,
                    two_state,
                )?
            {
                return Ok(words
                    .map(|word| {
                        self.builder.push_leaf(
                            CfgValueType::FourState {
                                width: word.width(),
                            },
                            CfgValueKind::FourStateConstant(word),
                        )
                    })
                    .collect());
            }
            if two_state != self.two_state_name(&id.name) {
                return Err(
                    "array copy requires equivalent two-state or four-state element types".into(),
                );
            }
            let source = self
                .array_value_type(&id.name)
                .ok_or_else(|| format!("`{}` is not an unpacked array value", id.name))?;
            array.check_copy_from(&source)?;
            return Ok((0..source.layout.len())
                .map(|ordinal| {
                    lower(
                        self,
                        &element_read(&id.name, &source.layout, ordinal, id.span),
                    )
                })
                .collect());
        }
        let elements = initializer_elements(expression, &array.layout, |count| {
            self.array_pattern_count(count)
        })?;
        Ok(elements.into_iter().map(|item| lower(self, item)).collect())
    }

    pub(super) fn array_pattern_count(&self, expression: &Expression) -> Option<i64> {
        if self.is_real_expression(expression) {
            return None;
        }
        self.constant(expression)
    }

    pub(super) fn declare_local_array(
        &mut self,
        block: BlockId,
        local: DigitalLocalId,
        dimensions: &[crate::ast::ArrayDimension],
        scope_names: &BTreeSet<String>,
    ) {
        if dimensions.is_empty() {
            return;
        }
        let span = dimensions[0].span;
        let mut axes = Vec::with_capacity(dimensions.len());
        for dimension in dimensions {
            let mut reads = BTreeSet::new();
            if !scope_names.is_empty() {
                collect_expression_reads(&dimension.start, &mut reads);
                collect_expression_reads(&dimension.end, &mut reads);
            }
            // The new name is visible in its initializer, after its dimensions.
            let saved = self.sv_visible_through;
            self.sv_visible_through =
                saved.map(|_| self.locals[usize::from(local)].span.start.saturating_sub(1));
            let bounds = if reads.iter().any(|name| scope_names.contains(name)) {
                None
            } else if dimension.by_size {
                self.array_pattern_count(&dimension.end)
                    .and_then(crate::ast::ArrayDimension::size_bounds)
            } else {
                self.constant(&dimension.start)
                    .zip(self.constant(&dimension.end))
            };
            self.sv_visible_through = saved;
            let Some(bounds) = bounds else {
                self.error(
                    if dimension.by_size {
                        "a process-local array size must be a positive integral constant"
                    } else {
                        "process-local array bounds must be constant signed 64-bit integers"
                    },
                    dimension.span,
                );
                return;
            };
            axes.push(bounds);
        }
        let Ok(layout) = crate::array_index::UnpackedArrayLayout::new(
            &axes,
            crate::semantic::max_array_elements().min(u32::MAX as usize),
        ) else {
            self.error(
                "a process-local array holds more elements than this computer's memory holds",
                span,
            );
            return;
        };
        let len = layout.len() as u32;
        let (msb, lsb) = if axes.len() == 1 {
            axes[0]
        } else {
            (0, i64::from(len) - 1)
        };
        if self.process.is_none() {
            self.locals[usize::from(local)].frame_array = Some(Box::new(RoutineArray {
                whole_values: false,
                layout,
                dimensions: axes,
                bounds: VectorBounds { msb, lsb },
            }));
            return;
        }
        if let Some(signal) = self.analog_local_signal(local) {
            let Some(declared) = self.arrays.get(&signal) else {
                self.invariant("analog local array has no shared layout", span);
                return;
            };
            let array = declared.storage;
            if array.lower != msb.min(lsb)
                || array.len != len
                || declared.declared_dimensions() != axes
            {
                self.invariant("analog local array disagrees with its shared layout", span);
                return;
            }
            let initial = self.read_local(block, local);
            for offset in 0..array.len {
                let index = array.lower + i64::from(offset);
                let signal = array.element(index).expect("validated shared array");
                self.bind_local_identity(local, signal, Some(index));
                self.builder.push(
                    block,
                    CfgValueType::Effect,
                    CfgValueKind::DigitalBlockingWrite {
                        target: DigitalWriteTarget {
                            signal,
                            select: DigitalWriteSelect::Whole,
                        },
                        value: initial,
                    },
                );
            }
            self.locals[usize::from(local)].array = Some((VectorBounds { msb, lsb }, array));
            self.locals[usize::from(local)].shared = Some(array.base);
            return;
        }
        let initial = (self.locals[usize::from(local)].const_lifetime
            != Some(crate::ast::ConstLifetime::Static))
        .then(|| (block, self.read_local(block, local)));
        self.store_array(
            local,
            RoutineArray {
                whole_values: false,
                layout,
                dimensions: axes,
                bounds: VectorBounds { msb, lsb },
            },
            initial,
            "",
        );
    }

    pub(super) fn store_array(
        &mut self,
        local: DigitalLocalId,
        shape: RoutineArray,
        initial: Option<(BlockId, ValueId)>,
        path: &str,
    ) {
        let RoutineArray {
            layout,
            dimensions,
            bounds: VectorBounds { msb, lsb },
            ..
        } = shape;
        let span = self.locals[usize::from(local)].span;
        let len = layout.len() as u32;
        let Some(base) = u32::try_from(self.signals.len()).ok() else {
            self.error(
                "process-local array signal IDs exceed supported storage",
                span,
            );
            return;
        };
        let array = DigitalArrayRef {
            base: DigitalSignalId::new(base),
            lower: msb.min(lsb),
            len,
        };
        if array.cell_range().is_none() {
            self.error(
                "process-local array signal IDs exceed supported storage",
                span,
            );
            return;
        }
        let declaration = &self.locals[usize::from(local)];
        let name = declaration.name.clone().expect("source local array");
        let mut storage_name = match self.process {
            Some(process) => format!("$local:{process}:{local}:{name}"),
            None => format!("{path}.{name}"),
        };
        loop {
            let prefix = format!("{storage_name}[");
            if !self
                .signals
                .iter()
                .any(|signal| signal.name == storage_name || signal.name.starts_with(&prefix))
            {
                break;
            }
            storage_name.insert(0, '$');
        }
        let metadata = DigitalArray {
            // Only the serialized signal layout stores a single axis
            // in bounds. A routine frame needs every axis for queries.
            dimensions: if dimensions.len() == 1 {
                Vec::new()
            } else {
                dimensions
            },
            name: storage_name.into(),
            bounds: (msb, lsb),
            storage: array,
        };
        for offset in 0..len {
            let index = array.lower + i64::from(offset);
            let signal = DigitalSignalId::new(base + offset);
            self.signals.push(DigitalSignal {
                synthetic: true,
                local: self.process.map(|process| DigitalLocalStorage {
                    process,
                    declaration: local,
                    name: name.clone(),
                    element: Some(index),
                }),
                initial_value: None,
                id: signal,
                name: metadata
                    .element_name_with_layout(&layout, offset as usize)
                    .expect("local array element"),
                kind: if declaration.real {
                    DigitalSignalKind::Real(DigitalRealResolution::Single)
                } else if declaration.two_state {
                    DigitalSignalKind::TwoState
                } else {
                    DigitalSignalKind::FourState
                },
                nettype: false,
                width: declaration.width,
                bounds: declaration
                    .packed
                    .then_some((declaration.bounds.msb, declaration.bounds.lsb)),
                signed: declaration.signed,
                integer: declaration.integer,
                procedurally_assignable: true,
                input_variable: false,
                sv_word: false,
                sv_layout: None,
                event: false,
                span: declaration.span.into(),
                origin: None,
            });
            if let Some((block, value)) = initial {
                self.builder.push(
                    block,
                    CfgValueType::Effect,
                    CfgValueKind::DigitalBlockingWrite {
                        target: DigitalWriteTarget {
                            signal,
                            select: DigitalWriteSelect::Whole,
                        },
                        value,
                    },
                );
            }
        }
        let bounds = VectorBounds { msb, lsb };
        self.local_arrays.push(metadata);
        self.locals[usize::from(local)].array = Some((bounds, array));
        // Shared marks this declaration as stored across waits; it is never
        // carried as a scalar resume argument or promoted a second time.
        self.locals[usize::from(local)].shared = Some(array.base);
    }

    pub(super) fn initialize_local_array(
        &mut self,
        block: BlockId,
        local: DigitalLocalId,
        expression: &Expression,
        constants: Option<&ResolvedConstants>,
    ) {
        let (_, array) = self.locals[usize::from(local)].array.expect("local array");
        let declaration = self
            .local_arrays
            .iter()
            .find(|declared| declared.storage.base == array.base)
            .or_else(|| self.arrays.get(&array.base))
            .expect("local array metadata");
        let layout = declaration.layout().expect("validated local array");
        let elements = match initializer_elements(expression, &layout, |count| {
            self.array_pattern_count(count)
        }) {
            Ok(elements) => elements,
            Err(message) => {
                self.error(message, expression.span());
                return;
            }
        };
        if let Some(constants) = constants {
            let source = &self.locals[usize::from(local)];
            for (offset, element) in elements.into_iter().enumerate() {
                let slot = layout
                    .declaration_slot(offset)
                    .expect("initializer element");
                let signal = &self.signals[usize::from(array.base) + slot];
                match constants::static_initializer(
                    &signal.name,
                    source.assignment_size(),
                    element,
                    element.span(),
                    constants,
                    self.time_scale,
                    self.sv_visible_through.map(|_| &*self),
                ) {
                    Ok(mut value) => {
                        if source.two_state
                            && let super::super::digital::DigitalInitialValue::FourState(bits) =
                                &mut value
                        {
                            bits.coerce_two_state();
                        }
                        self.signals[usize::from(array.base) + slot].initial_value = Some(value);
                    }
                    Err(errors) => {
                        self.diagnostics.extend(errors);
                        break;
                    }
                }
            }
            return;
        }
        let real = self.local_is_real(local);
        let size = self.local_size(local);
        // Evaluate the complete pattern before publishing it. Bounds preserve
        // authored order even though the element store uses increasing indices.
        let values: Vec<_> = elements
            .into_iter()
            .map(|value| {
                if real {
                    self.real_expression(block, value)
                } else {
                    let value = self.assigned_value(block, value, size);
                    self.resize(block, value, size.width, false)
                }
            })
            .collect();
        for (offset, value) in values.into_iter().enumerate() {
            let slot = layout
                .declaration_slot(offset)
                .expect("initializer element");
            let signal = DigitalSignalId::from(usize::from(array.base) + slot);
            self.builder.push(
                block,
                CfgValueType::Effect,
                CfgValueKind::DigitalBlockingWrite {
                    target: DigitalWriteTarget {
                        signal,
                        select: DigitalWriteSelect::Whole,
                    },
                    value,
                },
            );
        }
    }

    pub(super) fn frame_array(&self, name: &str) -> Option<DigitalLocalId> {
        self.lookup_local(name)
            .filter(|id| self.locals[usize::from(*id)].frame_array.is_some())
    }

    fn frame_element(
        &self,
        id: DigitalLocalId,
        index: ValueId,
        signed: bool,
    ) -> (u32, super::super::cfg::DigitalSlotIndex) {
        let local = &self.locals[usize::from(id)];
        let shape = local.frame_array.as_ref().expect("automatic array");
        (
            local.slot.expect("routine storage"),
            super::super::cfg::DigitalSlotIndex {
                value: index,
                signed,
                lower: shape.bounds.msb.min(shape.bounds.lsb),
                len: shape.layout.len() as u32,
            },
        )
    }

    pub(super) fn read_frame_array(
        &mut self,
        block: BlockId,
        id: DigitalLocalId,
        index: ValueId,
        signed: bool,
    ) -> ValueId {
        let ty = if self.local_is_real(id) {
            CfgValueType::Real
        } else {
            CfgValueType::FourState {
                width: self.local_width(id),
            }
        };
        let local = &self.locals[usize::from(id)];
        let kind = if self.constant_expression && local.slot.is_none() {
            // A declaration initializer has no frame. Read the selected
            // cell of a previously initialized static array directly.
            let Some((_, array)) = local.array else {
                return self.read_local(block, id);
            };
            CfgValueKind::DigitalArrayRead {
                array,
                index,
                signed,
            }
        } else {
            let (slot, index) = self.frame_element(id, index, signed);
            CfgValueKind::FrameSlotRead {
                slot,
                index: Some(index),
            }
        };
        let read = self.builder.push(block, ty, kind);
        if self.locals[usize::from(id)].two_state {
            self.convert_two_state(block, read)
        } else {
            read
        }
    }

    /// Return true when this write names an automatic array. Capture the
    /// coordinate once, including for a packed read-modify-write.
    pub(super) fn write_frame_array(
        &mut self,
        block: BlockId,
        target: &DigitalLValue,
        value: ValueId,
        nonblocking: bool,
    ) -> bool {
        use super::super::digital::DigitalArrayWriteSelect as Select;
        let name = match target {
            DigitalLValue::BitSelect { name, .. } => name,
            DigitalLValue::ArraySelect(access) => &access.name,
            DigitalLValue::IndexedPartSelect(select) => &select.name,
            _ => return false,
        };
        let Some(local) = self.frame_array(name) else {
            return false;
        };
        if nonblocking {
            self.error(
                "a nonblocking assignment cannot write an automatic array",
                target.span(),
            );
            return true;
        }
        let range = self.locals[usize::from(local)].bounds;
        let mut bounds = (range.msb, range.lsb);
        let mut coerce = false;
        let ((coordinate, signed), select) = match target {
            DigitalLValue::BitSelect { index, .. } => (
                (
                    self.array_index_value(block, index),
                    self.self_signed(index),
                ),
                Select::Whole,
            ),
            DigitalLValue::ArraySelect(access) => {
                let Some((indices, packed)) = access.split(self.array_rank(name)) else {
                    self.error(
                        "array subscript count does not match its declaration",
                        access.span,
                    );
                    return true;
                };
                let coordinate = self.array_element_index(block, name, &indices);
                let select = match packed {
                    None => Select::Whole,
                    Some(crate::ast::PackedSelect::Bit(bit)) => Select::Bit {
                        signed: self.self_signed(bit),
                        index: self.array_index_value(block, bit),
                    },
                    Some(crate::ast::PackedSelect::Part { msb, lsb }) => {
                        let Some(selected) = self.part_select_bounds(msb, lsb, range, access.span)
                        else {
                            return true;
                        };
                        Select::Part {
                            msb: selected.msb,
                            lsb: selected.lsb,
                        }
                    }
                };
                (coordinate, select)
            }
            DigitalLValue::IndexedPartSelect(select) => {
                if self.array_rank(name) != select.indices.len() {
                    self.error(
                        "an indexed part-select requires every unpacked coordinate",
                        select.span,
                    );
                    return true;
                }
                let Some(width) = self.indexed_part_width(select) else {
                    return true;
                };
                if let Some(member) = &select.member {
                    bounds = member.bounds;
                    coerce = member.coerce;
                }
                let indices: Vec<_> = select.indices.iter().collect();
                (
                    self.array_element_index(block, name, &indices),
                    Select::Indexed {
                        origin: select
                            .lowered_origin(|expression| self.array_index_value(block, expression)),
                        signed: self.self_signed(&select.base),
                        base: self.array_index_value(block, &select.base),
                        width,
                        ascending: select.ascending,
                    },
                )
            }
            _ => unreachable!(),
        };
        let (slot, index) = self.frame_element(local, coordinate, signed);
        let value = if self.local_is_real(local) {
            if !matches!(select, Select::Whole) {
                self.error("a real has no selectable bits", target.span());
                return true;
            }
            value
        } else {
            let width = self.lvalue_width(target);
            let value = self.resize(block, value, width, false);
            let value = if coerce {
                self.convert_two_state(block, value)
            } else {
                value
            };
            if matches!(select, Select::Whole) {
                value
            } else {
                let input = self.read_frame_array(block, local, coordinate, signed);
                self.builder.push(
                    block,
                    CfgValueType::FourState {
                        width: self.local_width(local),
                    },
                    CfgValueKind::DigitalPackedUpdate {
                        input,
                        bounds,
                        select,
                        value,
                    },
                )
            }
        };
        self.builder.push(
            block,
            CfgValueType::Effect,
            CfgValueKind::FrameSlotWrite {
                slot,
                index: Some(index),
                value,
            },
        );
        true
    }

    pub(super) fn local_read_dependencies(&self, local: DigitalLocalId) -> Vec<DigitalSignalId> {
        let declaration = &self.locals[usize::from(local)];
        if let Some((_, array)) = declaration.array {
            array
                .cell_range()
                .expect("validated local array")
                .map(DigitalSignalId::new)
                .collect()
        } else {
            declaration.shared.into_iter().collect()
        }
    }
}
