//! Continuous assignment sensitivity and whole-array copies (IEEE 1800-2017 7.6).
use super::super::digital::DigitalArrayRef;
use super::*;
use crate::array_values::{ArrayType, ElementType, initializer_elements};

/// Equal ordinals correspond even when each dimension runs the other way.
fn word(base: DigitalSignalId, ty: &ArrayType, ordinal: usize) -> DigitalSignalId {
    let slot = ty
        .layout
        .declaration_slot(ordinal)
        .expect("validated array ordinal");
    DigitalSignalId::new(base.index() + slot as u32)
}

impl ProcessLowerer<'_> {
    /// Do not turn N word connections into N² event subscriptions. Derive
    /// the prefix from the same signed, sized indices used by the read.
    pub(super) fn continuous_terms(&self, expr: &Expression) -> Vec<DigitalSensitivityTerm> {
        let mut reads = BTreeSet::new();
        collect_reads(expr, &mut reads, false);
        let mut terms = Vec::new();
        let mut arrays = std::collections::BTreeMap::new();
        let whole = |signal| DigitalSensitivityTerm::whole(signal, None);
        for name in reads {
            if let Some(array) = self.digital_array(&name) {
                arrays
                    .entry(array.base)
                    .or_insert_with(|| (array, Vec::new()));
            } else {
                terms.extend(self.read_dependencies(&name).into_iter().map(whole));
            }
        }
        if arrays.is_empty() {
            return terms;
        }
        let values = self.builder.values_so_far();
        for node in values {
            if let CfgValueKind::DigitalArrayRead {
                array,
                index,
                signed,
            } = node.kind
                && let Some((_, spans)) = arrays.get_mut(&array.base)
                && let Some((start, count, _)) =
                    super::super::digital_ownership::array_prefix(values, array, index, signed)
            {
                spans.push((start.index(), start.index() + count));
            }
        }
        for (array, mut spans) in arrays.into_values() {
            // Keep the conservative dependency for a non-indexed array use.
            if spans.is_empty() {
                let full = array.cell_range().expect("validated array storage");
                spans.push((full.start, full.end));
            }
            spans.sort_unstable();
            let mut covered = 0;
            for (start, end) in spans {
                terms.extend(
                    (start.max(covered)..end)
                        .map(DigitalSignalId::new)
                        .map(whole),
                );
                covered = covered.max(end);
            }
        }
        terms
    }

    pub(super) fn drive_array(
        mut self,
        assignment: &crate::semantic::AnalyzedContinuousAssign,
        storage: DigitalArrayRef,
        drivers: &mut DriverTable,
        processes: &mut Vec<CfgDigitalProcess>,
        allocate: &mut impl FnMut() -> DigitalProcessId,
    ) -> Result<(), Vec<DigitalLoweringDiagnostic>> {
        let span = assignment.span;
        let name = assignment.target.as_str();
        let value = &assignment.assignment.value;
        let refuse = |message: String| {
            vec![DigitalLoweringDiagnostic::refusal(
                message,
                value.span().into(),
            )]
        };
        let target = self.array_value_type(name).expect("resolved digital array");
        let ElementType::Integral { width, .. } = target.element else {
            return Err(refuse(
                "whole continuous array drivers require integral elements".into(),
            ));
        };
        let dest = |ordinal| DigitalWriteTarget {
            signal: word(storage.base, &target, ordinal),
            select: DigitalWriteSelect::Whole,
        };
        if let Expression::Identifier(id) = value {
            let source = self.digital_array(&id.name).ok_or_else(|| {
                refuse(format!(
                    "`{}` is not a digital unpacked array value",
                    id.name
                ))
            })?;
            let ty = self
                .array_value_type(&id.name)
                .expect("resolved digital array");
            target.check_copy_from(&ty).map_err(refuse)?;
            if self.two_state_name(name) != self.two_state_name(&id.name) {
                return Err(refuse(
                    "array copy requires equivalent two-state or four-state element types".into(),
                ));
            }
            // Do not wake N drivers for a change to one word. Resolve both
            // offsets here so no source subscript is evaluated at runtime.
            for ordinal in 0..target.layout.len() {
                let signal = word(source.base, &ty, ordinal);
                let id = allocate();
                let entry = self.builder.create_block();
                let read = self.builder.push(
                    entry,
                    CfgValueType::FourState { width },
                    CfgValueKind::DigitalSignalRead { signal },
                );
                self.drive_resolved(entry, dest(ordinal), (read, None), id, drivers, span);
                let builder = std::mem::replace(&mut self.builder, ProcessBuilder::new());
                processes.push(finish_continuous(
                    builder,
                    entry,
                    id,
                    vec![DigitalSensitivityTerm::whole(signal, None)],
                    self.time_scale,
                    span,
                )?);
            }
            return Ok(());
        }

        let elements = initializer_elements(value, &target.layout, |count| {
            self.array_pattern_count(count)
        })
        .map_err(refuse)?;
        let id = allocate();
        let entry = self.builder.create_block();
        // Evaluate the complete pattern before the first variable write.
        let size = self.signal_size(storage.base);
        let values: Vec<_> = elements
            .into_iter()
            .map(|element| self.assigned_value(entry, element, size))
            .collect();
        self.validate_analog_event_reads(value);
        if !self.diagnostics.is_empty() {
            return Err(self.diagnostics);
        }
        for (ordinal, value) in values.into_iter().enumerate() {
            self.drive_resolved(entry, dest(ordinal), (value, None), id, drivers, span);
        }
        let terms = self.continuous_terms(value);
        processes.push(finish_continuous(
            self.builder,
            entry,
            id,
            terms,
            self.time_scale,
            span,
        )?);
        Ok(())
    }
}
