//! Procedural continuous assignments (IEEE 1364-2005 section 9.3) as
//! override-table entries and override nodes.
//!
//! `force`, `release`, `assign` and `deassign` lower to one
//! [`CfgValueKind::DigitalOverride`] node naming a plan entry. The entry holds
//! the targets and, for `force` and `assign`, the right-hand side as its own
//! function: the right-hand side is continuous, so the host evaluates it when
//! the statement runs and again whenever an operand changes, outside any
//! activation of this process. Every process-local it reads or targets was
//! promoted to signal storage before lowering began.

use super::super::digital::{
    DigitalOverride, DigitalOverrideId, DigitalOverrideTarget, DigitalOverrideValue,
    DigitalProcessKind, DigitalWriteSelect,
};
use super::*;
use crate::ast::{DigitalProceduralContinuous, ProceduralContinuousKind};

impl ProcessLowerer<'_> {
    pub(super) fn procedural_continuous(
        &mut self,
        block: BlockId,
        statement: &DigitalProceduralContinuous,
    ) {
        // Icarus ignores a standalone override of an array word
        // whose fixed coordinate is unknown or outside the declaration.
        if self.calls.icarus_extensions
            && let DigitalLValue::BitSelect { name, index, .. } = &statement.target
            && let Some(array) = self.array_declaration(name)
            && (self.signals[usize::from(array.storage.base)].procedurally_assignable
                || matches!(
                    statement.kind,
                    ProceduralContinuousKind::Force | ProceduralContinuousKind::Release
                ))
            && self.array_rank(name) == 1
            && (self.constant(index).map_or_else(
                || self.unknown_selector(index),
                |coordinate| {
                    array
                        .layout()
                        .is_ok_and(|layout| layout.slot(&[coordinate], 0).is_err())
                },
            ))
        {
            return;
        }
        let mut targets = Vec::new();
        if !self.override_targets(statement.kind, &statement.target, &mut targets) {
            return;
        }
        let real = targets
            .iter()
            .any(|target| self.real_signal(target.target.signal));
        if real && targets.len() != 1 {
            self.error(
                format!(
                    "The `{}` statement cannot concatenate a real target; IEEE 1364-2005 section \
                     4.8 gives a real no bits to concatenate",
                    statement.kind.keyword()
                ),
                statement.target.span(),
            );
            return;
        }
        let value = match &statement.value {
            None => None,
            Some(rhs) => {
                if let Some(name) = impure_system_function(rhs) {
                    self.error(
                        format!(
                            "the right-hand side of a `{}` calls `{name}`; it is re-evaluated \
                             whenever an operand changes (IEEE 1364-2005 section 9.3), so it \
                             may call only pure system functions",
                            statement.kind.keyword()
                        ),
                        rhs.span(),
                    );
                    return;
                }
                let width: u32 = targets.iter().map(|target| target.width).sum();
                let size = if width == 1 && crate::parser::assignment_pattern(rhs) {
                    self.lvalue_size(&statement.target)
                } else {
                    AssignmentSize::vector(width)
                };
                let Some(value) = self.observed_value(rhs, Some(size), real, statement.span) else {
                    return;
                };
                Some(value)
            }
        };
        let site = DigitalOverrideId(self.calls.override_base + self.calls.overrides.len() as u32);
        self.calls.overrides.push(DigitalOverride {
            id: site,
            kind: statement.kind,
            targets,
            value,
            span: SourceSpanRef::from(statement.span),
        });
        self.builder.push(
            block,
            CfgValueType::Effect,
            CfgValueKind::DigitalOverride { site },
        );
    }

    /// Lower a right-hand side into its own function.
    /// Event controls are self-determined. An override imposes its target width.
    pub(super) fn observed_value(
        &mut self,
        rhs: &Expression,
        size: Option<AssignmentSize>,
        real: bool,
        span: Span,
    ) -> Option<DigitalOverrideValue> {
        let process_builder = std::mem::replace(&mut self.builder, ProcessBuilder::new());
        let entry = self.builder.create_block();
        self.builder.seal_block(entry);
        let result = if real {
            self.real_expression(entry, rhs)
        } else if let Some(size) = size {
            let value = self.assigned_value(entry, rhs, size);
            self.resize(entry, value, size.width, false)
        } else {
            self.expression(entry, rhs)
        };
        self.builder.set_terminator(entry, CfgTerminator::Return);
        self.builder.seal_all_blocks();
        let evaluator_builder = std::mem::replace(&mut self.builder, process_builder);
        let (function, outputs) = match evaluator_builder.finish_with_outputs(entry, &[result]) {
            Ok(finished) => finished,
            Err(error) => {
                self.invariant(
                    format!("digital observation function is invalid: {error}"),
                    span,
                );
                return None;
            }
        };
        let mut dependencies: Vec<DigitalSignalId> = Vec::new();
        for value in &function.values {
            match &value.kind {
                CfgValueKind::DigitalSignalRead { signal }
                | CfgValueKind::DigitalRealSignalRead { signal } => dependencies.push(*signal),
                CfgValueKind::DigitalArrayRead { array, .. } => {
                    if let Some(range) = array.cell_range() {
                        dependencies.extend(range.map(DigitalSignalId::new));
                    }
                }
                _ => {}
            }
        }
        dependencies.sort_unstable();
        dependencies.dedup();
        Some(DigitalOverrideValue {
            evaluator: CfgDigitalProcess {
                time_scale: self.time_scale,
                id: self.process.unwrap_or(DigitalProcessId::new(0)),
                kind: DigitalProcessKind::ContinuousAssign,
                function,
                static_sensitivity: None,
                span: SourceSpanRef::from(span),
                origin: None,
            },
            result: outputs[0],
            dependencies,
        })
    }

    /// A procedural override binds fixed storage for its lifetime. A
    /// variable coordinate is an invalid target even if it happens to hold
    /// a known value when the statement runs. Leave unresolved constant
    /// expression features to the ordinary driver diagnostics.
    fn override_write_target(
        &mut self,
        keyword: &str,
        name: &str,
        target: &DigitalLValue,
    ) -> Option<DigitalWriteTarget> {
        let mut reads = BTreeSet::new();
        collect_index_reads(target, &mut reads, false);
        let runtime_index = reads.iter().any(|read| {
            self.lookup_local(read).is_some()
                || self.index.contains_key(read.as_str())
                || self.analog_variables.contains_key(read.as_str())
                    && !self.constants.contains(read)
        });
        if runtime_index {
            let select = match target {
                DigitalLValue::BitSelect { .. } if self.digital_array(name).is_some() => {
                    "array index"
                }
                DigitalLValue::BitSelect { .. } => "bit select",
                DigitalLValue::IndexedPartSelect(_) => "base index or width",
                _ => "select",
            };
            self.invalid(
                format!(
                    "the {select} of `{name}` must be a constant in a procedural `{keyword}` target"
                ),
                target.span(),
            );
            return None;
        }
        let before = self.diagnostics.len();
        let resolved = self.write_target(target);
        if resolved.is_none() && self.diagnostics.len() == before {
            // A continuous driver with an invalid array coordinate can
            // simply emit no signal write. A composite force/release cannot
            // discard its other targets along with the invalid word.
            self.error(
                format!("a procedural `{keyword}` cannot bind this out-of-range word of `{name}` within an override"),
                target.span(),
            );
        }
        resolved
    }

    /// Resolve the targets of one statement, most significant first. A
    /// refused target has been reported when this returns `false`.
    fn override_targets(
        &mut self,
        kind: ProceduralContinuousKind,
        target: &DigitalLValue,
        out: &mut Vec<DigitalOverrideTarget>,
    ) -> bool {
        let variables_only = matches!(
            kind,
            ProceduralContinuousKind::Assign | ProceduralContinuousKind::Deassign
        );
        let keyword = kind.keyword();
        let (name, span) = match target {
            DigitalLValue::Concat { elements, .. } => {
                return elements
                    .iter()
                    .all(|element| self.override_targets(kind, element, out));
            }
            DigitalLValue::Identifier { name, span } => (name, *span),
            DigitalLValue::BitSelect { name, span, .. }
            | DigitalLValue::PartSelect { name, span, .. } => (name, *span),
            DigitalLValue::IndexedPartSelect(select) => (&select.name, select.span),
            DigitalLValue::ArraySelect(select) => (&select.name, select.span),
        };
        if let Some(array) = self.digital_array(name) {
            // A net array has a separate resolved signal for every word.
            // It is not a variable memory. The ordinary constant driver
            // selector gives the exact word, packed subrange and direction.
            if !variables_only
                && !self.signals[usize::from(array.base)].procedurally_assignable
                && !matches!(target, DigitalLValue::Identifier { .. })
            {
                let Some(target) = self.override_write_target(keyword, name, target) else {
                    return false;
                };
                let declared = &self.signals[usize::from(target.signal)];
                let width = if declared.kind.is_real() && target.select == DigitalWriteSelect::Whole
                {
                    0
                } else if let Some(width) = target.select.checked_width(declared.declared_range()) {
                    width
                } else {
                    self.error(
                        format!("the `{keyword}` target select of `{name}` has no valid width"),
                        span,
                    );
                    return false;
                };
                out.push(DigitalOverrideTarget { target, width });
                return true;
            }
            self.error(
                format!(
                    "The `{keyword}` statement names `{name}`, a memory or one of its words; IEEE \
                     1364-2005 section 9.3 does not allow either as its target"
                ),
                span,
            );
            return false;
        }
        let Some(signal) = self.resolved_signal(name) else {
            if self.ssa_local(name).is_some() {
                self.invariant(
                    format!("the `{keyword}` target `{name}` was not given signal storage"),
                    span,
                );
            } else {
                self.error(
                    format!(
                        "The `{keyword}` statement names `{name}`, which is not a digital \
                             signal"
                    ),
                    span,
                );
            }
            return false;
        };
        let declared = &self.signals[usize::from(signal)];
        let variable = declared.procedurally_assignable;
        let real = declared.kind.is_real();
        let range = declared.declared_range();
        if variables_only && !variable {
            self.error(
                format!(
                    "a procedural `{keyword}` names `{name}`, a net; IEEE 1364-2005 section \
                     9.3.1 allows only a variable or a concatenation of variables, and a net is \
                     overridden with `force`"
                ),
                span,
            );
            return false;
        }
        let select = if let DigitalLValue::Identifier { .. } = target {
            DigitalWriteSelect::Whole
        } else {
            if variable && !self.calls.icarus_extensions {
                self.error(
                    format!(
                        "The `{keyword}` statement names a bit- or part-select of the variable \
                         `{name}`; IEEE 1364-2005 section 9.3 allows a select of a net only"
                    ),
                    span,
                );
                return false;
            }
            if real {
                self.error(
                    format!(
                        "The `{keyword}` statement selects bits of the real `{name}`, which \
                             has none"
                    ),
                    span,
                );
                return false;
            }
            match self.override_write_target(keyword, name, target) {
                Some(resolved) => resolved.select,
                None => return false,
            }
        };
        let width = if real {
            0
        } else {
            match select.checked_width(range) {
                Some(width) => width,
                None => {
                    self.error(
                        format!("the `{keyword}` target select of `{name}` has no valid width"),
                        span,
                    );
                    return false;
                }
            }
        };
        out.push(DigitalOverrideTarget {
            target: DigitalWriteTarget { signal, select },
            width,
        });
        true
    }
}

/// Subscribe each right-hand side to the signals its user function calls
/// read, through every nested call.
///
/// A function body reads module signals the call's arguments do not name, and
/// the right-hand side is re-evaluated when any operand changes (IEEE
/// 1364-2005 section 9.3), so a value computed from one of those signals
/// follows it. A signal a called function writes is its own working storage
/// (a static argument, result or local), not an operand: subscribing to it
/// would only wake the right-hand side on its own evaluation.
///
/// A function of another top-level module is refused: this plan holds only
/// a stand-in for it, whose reads say nothing of the function's.
pub(super) fn subscribe_routine_reads(
    overrides: &mut [DigitalOverride],
    routines: &[super::super::digital::DigitalRoutine],
    external: &[super::super::digital::DigitalExternalRoutine],
    diagnostics: &mut Vec<DigitalLoweringDiagnostic>,
) {
    for site in overrides {
        let span = site.span;
        let Some(value) = site.value.as_mut() else {
            continue;
        };
        let mut pending: Vec<super::super::digital::DigitalRoutineId> =
            called_routines(&value.evaluator.function).collect();
        let mut visited = BTreeSet::new();
        let mut reads = BTreeSet::new();
        let mut writes = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            if let Some(external) = external.iter().find(|external| external.routine == id) {
                diagnostics.push(DigitalLoweringDiagnostic::refusal(
                    format!(
                        "the right-hand side calls function `{}.{}` of another top-level \
                         module, and a procedural continuous assignment does not yet follow \
                         the signals such a function reads (IEEE 1364-2005 section 9.3)",
                        external.root, external.name
                    ),
                    span,
                ));
                break;
            }
            let Some(routine) = routines.get(id.index()).filter(|routine| routine.id == id) else {
                continue;
            };
            pending.extend(called_routines(&routine.function));
            for node in &routine.function.values {
                match &node.kind {
                    CfgValueKind::DigitalSignalRead { signal }
                    | CfgValueKind::DigitalRealSignalRead { signal } => {
                        reads.insert(*signal);
                    }
                    CfgValueKind::DigitalArrayRead { array, .. } => {
                        if let Some(range) = array.cell_range() {
                            reads.extend(range.map(DigitalSignalId::new));
                        }
                    }
                    CfgValueKind::DigitalBlockingWrite { target, .. }
                    | CfgValueKind::DigitalNonblockingWrite { target, .. } => {
                        writes.insert(target.signal);
                    }
                    CfgValueKind::DigitalPackedBlockingWrite { signal, .. }
                    | CfgValueKind::DigitalPackedNonblockingWrite { signal, .. } => {
                        writes.insert(*signal);
                    }
                    CfgValueKind::DigitalArrayBlockingWrite { array, .. }
                    | CfgValueKind::DigitalArrayNonblockingWrite { array, .. } => {
                        if let Some(range) = array.cell_range() {
                            writes.extend(range.map(DigitalSignalId::new));
                        }
                    }
                    _ => {}
                }
            }
            for param in routine.params.iter().chain(routine.result.as_ref()) {
                if let super::super::digital::DigitalRoutineStorage::Signal(signal) = param.storage
                {
                    writes.insert(signal);
                }
            }
        }
        value
            .dependencies
            .extend(reads.difference(&writes).copied());
        value.dependencies.sort_unstable();
        value.dependencies.dedup();
    }
}

fn called_routines(
    function: &super::super::CfgFunction,
) -> impl Iterator<Item = super::super::digital::DigitalRoutineId> + '_ {
    function.values.iter().filter_map(|node| match node.kind {
        CfgValueKind::DigitalCall { routine, .. } => Some(routine),
        _ => None,
    })
}

/// The first system function a right-hand side calls that is not a pure
/// function of its arguments.
fn impure_system_function(expression: &Expression) -> Option<SmolStr> {
    let mut found = None;
    crate::ast::visit_expression(expression, &mut |expression| {
        if found.is_none()
            && let Expression::SystemFunction(function) = expression
            && super::super::digital::DigitalSystemCallKind::from_name(&function.name).is_some()
        {
            found = Some(function.name.clone());
        }
    });
    found
}
