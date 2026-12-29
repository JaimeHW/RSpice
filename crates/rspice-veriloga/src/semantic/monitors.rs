//! Analog monitor registration and observation (Verilog-AMS 2.4 §9.4.1).
//! The selector and trigger history are retained analog variables. They
//! commit with the task journal, roll back on retry and survive a checkpoint.

use super::*;
use crate::analog_tasks::{AnalogTaskCall, AnalogTaskKind, AnalogTaskOperand};

#[derive(Default)]
pub(super) struct Monitors {
    pub track_closes: bool,
    console: Option<(usize, usize)>,
    disabled: Option<usize>,
    sites: Vec<Observer>,
    files: Vec<FileAction>,
}

/// The descriptor is evaluated once where the source uses it. Resolve the
/// actions in source order after every site is known, since a close can
/// precede an initial registration in the source and run at a later point.
enum FileAction {
    Register { descriptor: usize, active: usize },
    Close { descriptor: usize },
}

struct Observer {
    active: usize,
    previous: usize,
    /// Console sites replace one another. File sites retain their descriptor.
    console_id: Option<usize>,
    arguments: Vec<(AnalogTaskOperand<Expression>, bool)>,
    span: Span,
}

fn slot(module: &mut AnalyzedModule) -> usize {
    let index = module.variables.len();
    module.variables.push(AnalyzedVariable {
        name: format!("$rspice$monitor {index}").into(),
        var_type: VarType::Real,
        value_type: ValueType::Real,
        is_state: false,
        retains_input: false,
        is_event_controlled: false,
        output: None,
    });
    index
}

fn read(module: &AnalyzedModule, index: usize, span: Span) -> Expression {
    Expression::Identifier(Identifier {
        name: module.variables[index].name.clone(),
        span,
    })
}

impl SemanticAnalyzer {
    fn monitor_write(
        &mut self,
        module: &AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
        var_index: usize,
        expression: Expression,
        span: Span,
    ) {
        let mut assignment = AnalyzedAssignment {
            occurrence_source: self.occurrence_source,
            target: module.variables[var_index].name.clone(),
            var_index,
            index: None,
            expression,
            site: self.next_analog_site(),
            expression_guard: self.active_site_guard(),
            expr_type: ValueType::Real,
            span,
            unfiltered_initial_step_guard: self.unfiltered_initial_step_guards.last().cloned(),
        };
        self.record_region(AnalyzedRegion::Assignment(assignment.clone()));
        assignment.expression =
            self.apply_guard(assignment.expression, read(module, var_index, span));
        sink.push(AnalyzedStatement::Assignment(assignment));
    }

    pub(super) fn control_monitor(
        &mut self,
        call: &CallStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) {
        let disabled = *self.monitors.disabled.get_or_insert_with(|| slot(module));
        let flag = if call.name == "$monitoroff" { 1.0 } else { 0.0 };
        self.monitor_write(
            module,
            sink,
            disabled,
            Self::number_expr(flag, call.span),
            call.span,
        );
        let (_, previous) = *self
            .monitors
            .console
            .get_or_insert_with(|| (slot(module), slot(module)));
        self.monitor_write(
            module,
            sink,
            previous,
            Self::number_expr(0.0, call.span),
            call.span,
        );
    }

    pub(super) fn register_monitor(
        &mut self,
        call: &CallStmt,
        kind: AnalogTaskKind,
        mut arguments: Vec<AnalogTaskOperand<Expression>>,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) {
        let span = call.span;
        let (active, previous, console_id) = if kind == AnalogTaskKind::Monitor {
            let (active, previous) = *self
                .monitors
                .console
                .get_or_insert_with(|| (slot(module), slot(module)));
            let id = self.monitors.sites.len() + 1;
            self.monitor_write(
                module,
                sink,
                active,
                Self::number_expr(id as f64, span),
                span,
            );
            (active, previous, Some(id))
        } else {
            let active = slot(module);
            let AnalogTaskOperand::Integer(descriptor) = &mut arguments[0] else {
                unreachable!("checked file descriptor")
            };
            let selected = std::mem::replace(descriptor, read(module, active, span));
            let descriptor = self.file_descriptor(selected, span, module, sink);
            self.monitors
                .files
                .push(FileAction::Register { descriptor, active });
            (active, slot(module), None)
        };
        // Inspect the source before $realtime is scaled to module time.
        // A clock in a compound expression remains a normal trigger.
        let arguments = arguments
            .into_iter()
            .zip(&call.args)
            .enumerate()
            .map(|(index, (value, raw))| {
                let clock = matches!(raw, Expression::SystemFunction(f) if
                matches!(f.name.as_str(), "$abstime" | "$realtime"));
                let trigger = !clock && (index != 0 || console_id.is_some());
                (value, trigger)
            })
            .collect();
        self.monitors.sites.push(Observer {
            active,
            previous,
            console_id,
            arguments,
            span,
        });
    }

    pub(super) fn close_monitors(
        &mut self,
        descriptor: &mut Expression,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) {
        let closing = self.file_descriptor(descriptor.clone(), span, module, sink);
        *descriptor = read(module, closing, span);
        self.monitors.files.push(FileAction::Close {
            descriptor: closing,
        });
    }

    fn file_descriptor(
        &mut self,
        value: Expression,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> usize {
        let name = format!("$rspice$monitor_fd {}", module.variables.len());
        let index = self.ensure_task_variable(&name, 0.0, module, span);
        self.monitor_write(module, sink, index, value, span);
        index
    }

    fn resolve_file_monitors(
        &mut self,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let files: Vec<_> = self
            .monitors
            .sites
            .iter()
            .filter(|site| site.console_id.is_none())
            .map(|site| (site.active, site.previous, site.span))
            .collect();
        let Some(&(_, _, span)) = files.first() else {
            return Ok(());
        };
        for action in std::mem::take(&mut self.monitors.files) {
            match action {
                FileAction::Register { descriptor, active } => {
                    let fd = read(module, descriptor, span);
                    let invoked =
                        Self::binary_expr(BinaryOp::Ne, fd.clone(), Self::number_expr(0.0, span));
                    self.observe_if(invoked, module, sink, |this, module, sink| {
                        this.monitor_write(module, sink, active, fd, span);
                        Ok(())
                    })?;
                }
                FileAction::Close { descriptor } => {
                    for &(active, previous, span) in &files {
                        let matches = Self::binary_expr(
                            BinaryOp::Eq,
                            read(module, active, span),
                            read(module, descriptor, span),
                        );
                        self.observe_if(matches, module, sink, |this, module, sink| {
                            for index in [active, previous] {
                                this.monitor_write(
                                    module,
                                    sink,
                                    index,
                                    Self::number_expr(0.0, span),
                                    span,
                                );
                            }
                            Ok(())
                        })?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Record both the structured branch and its flat executable guard.
    fn observe_if(
        &mut self,
        condition: Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
        body: impl FnOnce(
            &mut Self,
            &mut AnalyzedModule,
            &mut Vec<AnalyzedStatement>,
        ) -> CompileResult<()>,
    ) -> CompileResult<()> {
        let span = condition.span();
        let (guard, condition_site) =
            self.snapshot_guard_with_site(condition.clone(), span, module, sink)?;
        self.guard_stack.push(guard);
        self.open_region();
        body(self, module, sink)?;
        let then_body = self.close_region();
        self.guard_stack.pop();
        self.record_region(AnalyzedRegion::Conditional {
            condition,
            condition_site,
            then_body,
            else_body: Vec::new(),
            span,
        });
        Ok(())
    }

    pub(super) fn finish_monitors(
        &mut self,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        self.resolve_file_monitors(module, sink)?;
        for site in std::mem::take(&mut self.monitors.sites) {
            let span = site.span;
            let active = read(module, site.active, span);
            let (kind, enabled) = if let Some(id) = site.console_id {
                let mut enabled = Self::binary_expr(
                    BinaryOp::Eq,
                    active.clone(),
                    Self::number_expr(id as f64, span),
                );
                if let Some(disabled) = self.monitors.disabled {
                    enabled = Self::binary_expr(
                        BinaryOp::And,
                        enabled,
                        Self::not_expr(read(module, disabled, span)),
                    );
                }
                (AnalogTaskKind::Monitor, enabled)
            } else {
                (
                    AnalogTaskKind::FileMonitor,
                    Self::binary_expr(BinaryOp::Ne, active.clone(), Self::number_expr(0.0, span)),
                )
            };
            self.observe_if(enabled, module, sink, |this, module, sink| {
                let mut changed = Self::binary_expr(
                    BinaryOp::Ne,
                    active.clone(),
                    read(module, site.previous, span),
                );
                let mut arguments = Vec::with_capacity(site.arguments.len());
                let mut updates = Vec::new();
                for (mut operand, trigger) in site.arguments {
                    if trigger
                        && let AnalogTaskOperand::Real(value)
                        | AnalogTaskOperand::Integer(value)
                        | AnalogTaskOperand::StringIndex { index: value, .. } = &mut operand
                    {
                        let current = slot(module);
                        let previous = slot(module);
                        let sample = std::mem::replace(value, read(module, current, span));
                        this.monitor_write(module, sink, current, sample, span);
                        changed = Self::binary_expr(
                            BinaryOp::Or,
                            changed,
                            Self::binary_expr(
                                BinaryOp::Ne,
                                value.clone(),
                                read(module, previous, span),
                            ),
                        );
                        updates.push((previous, value.clone()));
                    }
                    arguments.push(operand);
                }
                this.observe_if(changed, module, sink, |this, _, sink| {
                    let mut task = AnalogTaskCall {
                        kind,
                        site: this.next_analog_site().0,
                        instance: Default::default(),
                        arguments,
                        span,
                        guard: None,
                        initialization: false,
                    };
                    this.record_region(AnalyzedRegion::Task(task.clone()));
                    task.guard = this.current_guard();
                    sink.push(AnalyzedStatement::Task(task));
                    Ok(())
                })?;
                for (index, value) in updates {
                    this.monitor_write(module, sink, index, value, span);
                }
                this.monitor_write(module, sink, site.previous, active, span);
                Ok(())
            })?;
        }
        Ok(())
    }
}
