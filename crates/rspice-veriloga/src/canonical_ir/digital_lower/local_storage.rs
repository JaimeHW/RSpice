//! Promote only observable or deferred static locals into the shared signal store.
use super::super::digital::{DigitalInitialValue, DigitalLocalStorage};
use super::*;

impl ProcessLowerer<'_> {
    pub(super) fn analog_local_signal(&mut self, local: DigitalLocalId) -> Option<DigitalSignalId> {
        let declaration = &self.locals[usize::from(local)];
        let name = self.analog_local_inputs.get(&declaration.span)?;
        if let Some(signal) = self.index.get(name.as_str()) {
            Some(*signal)
        } else {
            self.invariant("analog local input has no shared signal", declaration.span);
            None
        }
    }

    pub(super) fn bind_local_identity(
        &mut self,
        local: DigitalLocalId,
        signal: DigitalSignalId,
        element: Option<i64>,
    ) {
        self.signals[usize::from(signal)].local = Some(DigitalLocalStorage {
            element,
            process: self
                .process
                .expect("local declaration belongs to a process"),
            declaration: local,
            name: self.locals[usize::from(local)]
                .name
                .clone()
                .expect("source local"),
        });
    }

    pub(super) fn prepare_local_storage(
        &mut self,
        entry: BlockId,
        process: DigitalProcessId,
        statement: &DigitalStatement,
    ) {
        let mut required = BTreeSet::new();
        self.storage_dependencies(statement, &mut required);
        // Forked branches share their parent's variables (IEEE 1364-2005
        // section 9.8.2), and a branch starts with no value of its parent's
        // in hand, so every named variable of a forking process is stored.
        if contains_fork(statement) {
            required.extend(
                self.locals
                    .iter()
                    .enumerate()
                    .filter(|(_, local)| local.name.is_some())
                    .map(|(id, _)| DigitalLocalId::from(id)),
            );
        }
        required.extend(self.locals.iter().enumerate().filter_map(|(id, local)| {
            self.analog_local_inputs
                .contains_key(&local.span)
                .then_some(DigitalLocalId::from(id))
        }));
        required.extend(self.named_locals.iter().map(|(local, _)| *local));
        // Read every startup SSA definition before changing any local's representation.
        let initial: Vec<_> = required
            .into_iter()
            .filter(|local| self.locals[usize::from(*local)].shared.is_none())
            .collect::<Vec<_>>()
            .into_iter()
            .map(|local| (local, self.read_local(entry, local)))
            .collect();
        for (local, value) in initial {
            if let Some(signal) = self.analog_local_signal(local) {
                self.bind_local_identity(local, signal, None);
                self.locals[usize::from(local)].shared = Some(signal);
                self.install_local_value(entry, local, signal, value);
                continue;
            }
            let declaration = &self.locals[usize::from(local)];
            let name = declaration.name.clone().expect("source local");
            // A named block's variable a dump lists goes by its hierarchical
            // name, which no declared signal can take.
            let mut storage_name = self
                .named_locals
                .iter()
                .find(|(named, _)| *named == local)
                .map_or_else(
                    || format!("$local:{process}:{local}:{name}"),
                    |(_, path)| path.to_string(),
                );
            // Escaped source identifiers may contain arbitrary punctuation.
            while self
                .signals
                .iter()
                .any(|signal| signal.name == storage_name)
            {
                storage_name.insert(0, '$');
            }
            let signal = DigitalSignalId::from(self.signals.len());
            self.signals.push(DigitalSignal {
                synthetic: true,
                local: Some(DigitalLocalStorage {
                    element: None,
                    process,
                    declaration: local,
                    name,
                }),
                initial_value: None,
                id: signal,
                name: storage_name.into(),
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
            self.locals[usize::from(local)].shared = Some(signal);
            self.install_local_value(entry, local, signal, value);
        }
    }

    // Only the declaration initializer sees these values. A const variable
    // cannot become an elaboration constant in a range or generate expression.
    pub(super) fn static_dependencies(
        &self,
        init: &Expression,
        values: &mut std::borrow::Cow<'_, ResolvedConstants>,
        is_const: bool,
    ) -> Result<(), String> {
        let mut reads = BTreeSet::new();
        collect_expression_reads(init, &mut reads);
        for read in reads {
            if let Some(id) = self.lookup_local(&read) {
                let source = &self.locals[usize::from(id)];
                // A const array publishes all its cells together before the
                // following declaration. A self-reference has no value yet.
                let initialized_array = source.const_lifetime
                    == Some(crate::ast::ConstLifetime::Static)
                    && source.array.is_some_and(|(_, array)| {
                        self.signals[usize::from(array.base)]
                            .initial_value
                            .is_some()
                    });
                if source.static_const.is_some() || initialized_array {
                    // Pass local values through the lexical scope so a call in
                    // this initializer still sees its own module parameters.
                    continue;
                }
            } else if let Some(id) = self.index.get(read.as_str()) {
                let source = &self.signals[usize::from(*id)];
                if self.constants.static_words.contains(read.as_str())
                    && let Some(DigitalInitialValue::FourState(bits)) = &source.initial_value
                {
                    values.to_mut().initialize_local_const(
                        &SmolStr::from(read),
                        bits,
                        source.bounds.map(|(msb, lsb)| VectorBounds { msb, lsb }),
                        source.signed,
                    );
                    continue;
                }
            } else {
                continue;
            }
            if is_const {
                // A type query is allowed to name a mutable object.
                let mut value_reads = BTreeSet::new();
                collect_reads(init, &mut value_reads, false);
                if value_reads.contains(&read) {
                    return Err(format!(
                        "A static const initializer needs a known constant value for `{read}`."
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn initialize_static_scalar(
        &mut self,
        block: BlockId,
        local: DigitalLocalId,
        name: &str,
        init: &Expression,
        constants: &ResolvedConstants,
    ) {
        let declaration = &self.locals[usize::from(local)];
        let mut value = match constants::static_initializer(
            name,
            declaration.assignment_size(),
            init,
            declaration.span,
            constants,
            self.time_scale,
            self.sv_visible_through.map(|_| &*self),
        ) {
            Ok(value) => value,
            Err(errors) => {
                self.diagnostics.extend(errors);
                return;
            }
        };
        let declaration = &mut self.locals[usize::from(local)];
        if let DigitalInitialValue::FourState(bits) = &mut value {
            if declaration.two_state {
                bits.coerce_two_state();
            }
            if declaration.const_lifetime.is_some() {
                declaration.static_const = Some(Box::new(bits.clone()));
            }
            if declaration.shared.is_none() {
                let id = self.builder.push_leaf(
                    CfgValueType::FourState {
                        width: bits.width(),
                    },
                    CfgValueKind::FourStateConstant(bits.clone()),
                );
                self.builder
                    .write_variable(CfgVariable::DigitalLocal(local), block, id);
            }
        }
        if let Some(signal) = declaration.shared {
            self.signals[usize::from(signal)].initial_value = Some(value);
        }
    }

    fn install_local_value(
        &mut self,
        entry: BlockId,
        local: DigitalLocalId,
        signal: DigitalSignalId,
        value: ValueId,
    ) {
        if let Some(bits) = self.locals[usize::from(local)].static_const.take() {
            self.signals[usize::from(signal)].initial_value =
                Some(DigitalInitialValue::FourState(*bits));
        } else {
            self.write_local(entry, local, value);
        }
    }

    fn mark_names(&self, names: &BTreeSet<String>, required: &mut BTreeSet<DigitalLocalId>) {
        required.extend(names.iter().filter_map(|name| self.lookup_local(name)));
    }

    fn mark_target(&self, target: &DigitalLValue, required: &mut BTreeSet<DigitalLocalId>) {
        match target {
            DigitalLValue::Identifier { name, .. }
            | DigitalLValue::BitSelect { name, .. }
            | DigitalLValue::PartSelect { name, .. } => {
                if let Some(local) = self.lookup_local(name) {
                    required.insert(local);
                }
            }
            DigitalLValue::ArraySelect(access) => {
                if let Some(local) = self.lookup_local(&access.name) {
                    required.insert(local);
                }
            }
            DigitalLValue::IndexedPartSelect(select) => {
                if let Some(local) = self.lookup_local(&select.name) {
                    required.insert(local);
                }
            }
            DigitalLValue::Concat { elements, .. } => {
                for element in elements {
                    self.mark_target(element, required);
                }
            }
        }
    }

    fn mark_explicit_event(
        &self,
        event: &crate::ast::EventControl,
        required: &mut BTreeSet<DigitalLocalId>,
    ) {
        if let crate::ast::Sensitivity::Explicit(terms) = &event.sensitivity {
            let mut names = BTreeSet::new();
            for term in terms {
                collect_expression_reads(&term.signal, &mut names);
            }
            self.mark_names(&names, required);
        }
    }

    fn assignment_storage_dependencies(
        &self,
        assign: &DigitalAssign,
        nonblocking: bool,
        required: &mut BTreeSet<DigitalLocalId>,
    ) {
        if nonblocking {
            self.mark_target(&assign.target, required);
        }
        if let Some(TimingControl::Event(event)) = &assign.timing {
            self.mark_explicit_event(event, required);
            if matches!(event.sensitivity, crate::ast::Sensitivity::Implicit) {
                let mut names = BTreeSet::new();
                assignment_reads(assign, &mut names);
                self.mark_names(&names, required);
            }
        }
    }

    fn storage_dependencies(
        &mut self,
        statement: &DigitalStatement,
        required: &mut BTreeSet<DigitalLocalId>,
    ) {
        match statement {
            DigitalStatement::Block(block) | DigitalStatement::Fork(block) => {
                let Some(scope) = self.static_scopes.get(&block.span).cloned() else {
                    return;
                };
                self.scopes.push(scope);
                for statement in &block.statements {
                    self.storage_dependencies(statement, required);
                }
                self.scopes.pop();
            }
            DigitalStatement::BlockingAssign(assign) => {
                self.assignment_storage_dependencies(assign, false, required)
            }
            DigitalStatement::NonblockingAssign(assign) => {
                self.assignment_storage_dependencies(assign, true, required)
            }
            DigitalStatement::Timing(timing) => {
                if let TimingControl::Event(event) = &timing.control {
                    self.mark_explicit_event(event, required);
                    if matches!(event.sensitivity, crate::ast::Sensitivity::Implicit) {
                        if let Some(guarded) = &timing.statement {
                            self.scoped_reads(guarded, required, &mut BTreeSet::new());
                        }
                    }
                }
                if let Some(statement) = &timing.statement {
                    self.storage_dependencies(statement, required);
                }
            }
            DigitalStatement::Conditional(conditional) => {
                self.storage_dependencies(&conditional.then_branch, required);
                if let Some(branch) = &conditional.else_branch {
                    self.storage_dependencies(branch, required);
                }
            }
            DigitalStatement::Case(case) => {
                for item in &case.items {
                    self.storage_dependencies(&item.statement, required);
                }
                if let Some(default) = &case.default {
                    self.storage_dependencies(default, required);
                }
            }
            DigitalStatement::For(statement) => {
                for assign in statement.init.iter().chain(&*statement.update) {
                    self.assignment_storage_dependencies(assign, false, required);
                }
                self.storage_dependencies(&statement.body, required);
            }
            DigitalStatement::While(statement) => {
                self.storage_dependencies(&statement.body, required)
            }
            DigitalStatement::Repeat(statement) => {
                self.storage_dependencies(&statement.body, required)
            }
            DigitalStatement::Forever(statement) => {
                self.storage_dependencies(&statement.body, required)
            }
            // A `$strobe`/`$monitor` reads its arguments in the monitor region,
            // outside any activation of this process, so every local it names
            // must live in signal storage (design P2 section 5.2).
            DigitalStatement::SystemTask(task)
                if crate::canonical_ir::digital::DigitalSystemCallKind::from_name(&task.name)
                    .is_some_and(|kind| kind.is_observer()) =>
            {
                let mut names = BTreeSet::new();
                for argument in &task.args {
                    collect_expression_reads(argument, &mut names);
                }
                self.mark_names(&names, required);
            }
            DigitalStatement::Wait(wait) => {
                // The condition is an event expression the thread waits on.
                let mut names = BTreeSet::new();
                collect_expression_reads(&wait.condition, &mut names);
                self.mark_names(&names, required);
                if let Some(statement) = &wait.statement {
                    self.storage_dependencies(statement, required);
                }
            }
            // A procedural continuous assignment's right-hand side is
            // re-evaluated outside any activation of this process, and its
            // target is overridden in the store: both live in signal storage.
            DigitalStatement::ProceduralContinuous(statement) => {
                let mut names = BTreeSet::new();
                for (name, _) in statement.target.written_names() {
                    names.insert(name.to_string());
                }
                if let Some(value) = &statement.value {
                    collect_expression_reads(value, &mut names);
                }
                self.mark_names(&names, required);
            }
            DigitalStatement::SystemTask(_)
            | DigitalStatement::TaskEnable(_)
            | DigitalStatement::Jump(..)
            | DigitalStatement::Disable(_)
            | DigitalStatement::EventTrigger(_)
            | DigitalStatement::Null(_) => {}
        }
    }

    /// Resolve reads at their lexical occurrence, including nested declarations
    /// that shadow a name visible at the surrounding implicit event control.
    fn scoped_reads(
        &mut self,
        statement: &DigitalStatement,
        locals: &mut BTreeSet<DigitalLocalId>,
        module: &mut BTreeSet<String>,
    ) {
        if let DigitalStatement::Block(block) | DigitalStatement::Fork(block) = statement {
            let Some(scope) = self.static_scopes.get(&block.span).cloned() else {
                return;
            };
            self.scopes.push(scope);
            // A declaration assignment on entry reads its initializer as
            // part of the guarded statement. Static startup does not.
            let automatic = self
                .calls
                .threads
                .routine
                .as_ref()
                .is_some_and(|r| r.automatic_blocks);
            let lifetime = (!automatic).then_some(crate::ast::ConstLifetime::Automatic);
            for (offset, _, init) in Self::block_initializers(block, lifetime) {
                let saved = self.sv_visible_through;
                self.sv_visible_through = saved.map(|_| offset);
                let mut names = BTreeSet::new();
                self.event_expression_reads(init, &mut names);
                self.bind_event_reads(names, locals, module);
                self.sv_visible_through = saved;
            }
            for statement in &block.statements {
                self.scoped_reads(statement, locals, module);
            }
            let scope = self.scopes.pop().expect("guarded block");
            if Self::loop_scope(block) {
                // Only the implicitly declared loop variables leave scope.
                // An earlier initializer may read an outer name they hide.
                for id in scope {
                    locals.remove(&id);
                }
            }
            return;
        }
        let mut names = BTreeSet::new();
        let mut children = Vec::new();
        match statement {
            DigitalStatement::BlockingAssign(assign)
            | DigitalStatement::NonblockingAssign(assign) => {
                self.assignment_event_reads(assign, &mut names);
            }
            DigitalStatement::Conditional(conditional) => {
                self.event_expression_reads(&conditional.condition, &mut names);
                children.push(conditional.then_branch.as_ref());
                children.extend(conditional.else_branch.as_deref());
            }
            DigitalStatement::Case(case) => {
                self.event_expression_reads(&case.selector, &mut names);
                for item in &case.items {
                    for label in &item.labels {
                        self.event_expression_reads(label, &mut names);
                    }
                    children.push(&item.statement);
                }
                children.extend(case.default.as_deref());
            }
            DigitalStatement::For(statement) => {
                self.loop_reads(statement, locals, module);
                return;
            }
            DigitalStatement::While(statement) => {
                self.event_expression_reads(&statement.condition, &mut names);
                children.push(statement.body.as_ref());
            }
            DigitalStatement::Repeat(statement) => {
                self.event_expression_reads(&statement.count, &mut names);
                children.push(statement.body.as_ref());
            }
            DigitalStatement::Forever(statement) => children.push(statement.body.as_ref()),
            DigitalStatement::Timing(timing) => {
                if let TimingControl::Delay(delay) = &timing.control {
                    self.event_expression_reads(&delay.value, &mut names);
                }
                children.extend(timing.statement.as_deref());
            }
            DigitalStatement::SystemTask(task) => {
                for argument in &task.args {
                    self.event_expression_reads(argument, &mut names);
                }
            }
            DigitalStatement::TaskEnable(enable) => {
                for argument in &enable.args {
                    self.event_expression_reads(argument, &mut names);
                }
            }
            DigitalStatement::Fork(_) => unreachable!("fork handled above"),
            DigitalStatement::Wait(wait) => {
                // IEEE 1364-2005 §9.7.5 excludes the wait condition from
                // an outer @*. The wait has its own storage dependency above.
                // A use in the body still contributes to the outer read set.
                children.extend(wait.statement.as_deref());
            }
            DigitalStatement::ProceduralContinuous(statement) => {
                if let Some(value) = &statement.value {
                    self.event_expression_reads(value, &mut names);
                }
            }
            DigitalStatement::Jump(crate::ast::DigitalJump::Return(Some(value)), _) => {
                self.event_expression_reads(value, &mut names)
            }
            DigitalStatement::Jump(..)
            | DigitalStatement::Disable(_)
            | DigitalStatement::EventTrigger(_)
            | DigitalStatement::Null(_) => {}
            DigitalStatement::Block(_) => unreachable!("block handled above"),
        }
        self.bind_event_reads(names, locals, module);
        for child in children {
            self.scoped_reads(child, locals, module);
        }
    }

    fn bind_event_reads(
        &self,
        names: BTreeSet<String>,
        locals: &mut BTreeSet<DigitalLocalId>,
        module: &mut BTreeSet<String>,
    ) {
        for name in names {
            if let Some(local) = self.lookup_local(&name) {
                // An automatic const cannot change during a wait. When
                // declared inside @*, its initializer provides the reads.
                if self.locals[usize::from(local)].const_lifetime
                    != Some(crate::ast::ConstLifetime::Automatic)
                {
                    locals.insert(local);
                }
            } else {
                module.insert(name);
            }
        }
    }

    /// A `for` loop's reads, less its control variable.
    ///
    /// IEEE 1364-2005 section 9.7.5 lists every read, the loop index among
    /// them. Icarus Verilog leaves the index out of an implicit event control
    /// (its default `-gshared-loop-index`), and only the reads the loop
    /// statement itself makes: a read of the index elsewhere in the guarded
    /// statement still counts. Without that, two `always @*` processes that
    /// share one integer `i` as a loop index wake each other forever.
    fn loop_reads(
        &mut self,
        statement: &crate::ast::DigitalFor,
        locals: &mut BTreeSet<DigitalLocalId>,
        module: &mut BTreeSet<String>,
    ) {
        let mut names = BTreeSet::new();
        for assign in statement.init.iter().chain(&*statement.update) {
            self.assignment_event_reads(assign, &mut names);
        }
        self.event_expression_reads(&statement.condition, &mut names);
        let mut loop_locals = BTreeSet::new();
        let mut loop_module = BTreeSet::new();
        self.bind_event_reads(names, &mut loop_locals, &mut loop_module);
        self.scoped_reads(&statement.body, &mut loop_locals, &mut loop_module);
        for assign in &statement.init {
            let DigitalLValue::Identifier { name, .. } = &assign.target else {
                continue;
            };
            match self.lookup_local(name) {
                Some(local) => {
                    loop_locals.remove(&local);
                }
                None => {
                    loop_module.remove(name.as_str());
                }
            }
        }
        locals.extend(loop_locals);
        module.extend(loop_module);
    }

    /// Resolve @* at its lexical occurrence (IEEE 1364-2005 9.7.5). A sibling
    /// in a fork can change automatic storage while this branch is waiting.
    pub(super) fn implicit_wait(
        &mut self,
        block: BlockId,
        statement: Option<&DigitalStatement>,
    ) -> DigitalWait {
        let mut locals = BTreeSet::new();
        let mut module = BTreeSet::new();
        if let Some(statement) = statement {
            self.scoped_reads(statement, &mut locals, &mut module);
        }
        self.wait_for_reads(block, &locals, module)
    }

    pub(super) fn assignment_event_wait(
        &mut self,
        block: BlockId,
        event: &crate::ast::EventControl,
        assign: &DigitalAssign,
        nonblocking: bool,
    ) -> DigitalWait {
        if !matches!(event.sensitivity, crate::ast::Sensitivity::Implicit) {
            return self.event_wait(block, event, None);
        }
        // The count and RHS were sampled at encounter. Only the RHS and
        // target selectors contribute to the implicit event, even for repeat.
        self.validate_analog_event_reads(&assign.value);
        let mut reads = BTreeSet::new();
        assignment_reads(assign, &mut reads);
        if nonblocking
            && let Some(name) = reads.iter().find(|name| {
                self.lookup_local(name)
                    .is_some_and(|id| self.locals[usize::from(id)].slot.is_some())
            })
        {
            // IEEE 1800-2017 13.3.2. The observer could outlive the activation.
            self.error(format!("a nonblocking assignment event control cannot use `{name}`, an automatic variable"), event.span);
            return DigitalWait::Event(Vec::new());
        }
        let mut locals = BTreeSet::new();
        let mut module = BTreeSet::new();
        self.bind_event_reads(reads, &mut locals, &mut module);
        self.wait_for_reads(block, &locals, module)
    }

    fn wait_for_reads(
        &mut self,
        block: BlockId,
        locals: &BTreeSet<DigitalLocalId>,
        module: BTreeSet<String>,
    ) -> DigitalWait {
        use super::super::digital::DigitalEventExpression;
        let signals: BTreeSet<_> = locals
            .iter()
            .flat_map(|&local| self.local_read_dependencies(local))
            // Resolve module bindings directly: an outer shadow must not replace
            // a read already resolved in a nested lexical region.
            .chain(
                module
                    .into_iter()
                    .flat_map(|name| self.module_read_dependencies(&name)),
            )
            .collect();
        let mut expressions = Vec::new();
        if self.calls.threads.in_fork && self.calls.threads.routine.is_some() && !locals.is_empty()
        {
            // Exclude automatic declarations inside the guarded statement.
            // They do not exist until this control resumes.
            for id in self.locals_in_scope() {
                let local = &self.locals[usize::from(id)];
                if local.slot.is_none() || !locals.contains(&id) {
                    continue;
                }
                let frame_count = local
                    .frame_array
                    .as_ref()
                    .and_then(|a| std::num::NonZeroU32::new(a.layout.len() as u32));
                expressions.push(DigitalEventExpression {
                    value: self.read_local(block, id),
                    edge: None,
                    assignment: None,
                    frame_count,
                });
            }
        }
        if expressions.is_empty() {
            // An empty read set parks indefinitely but can still be disabled.
            return DigitalWait::Event(
                signals
                    .into_iter()
                    .map(|signal| DigitalSensitivityTerm::whole(signal, None))
                    .collect(),
            );
        }
        // A mixed wait shares the same frame binding and checkpoint as an
        // explicit event expression. Each term observes its own value.
        for signal in signals {
            let declaration = &self.signals[usize::from(signal)];
            let (ty, kind) = if declaration.kind.is_real() {
                (
                    CfgValueType::Real,
                    CfgValueKind::DigitalRealSignalRead { signal },
                )
            } else {
                (
                    CfgValueType::FourState {
                        width: declaration.width,
                    },
                    CfgValueKind::DigitalSignalRead { signal },
                )
            };
            expressions.push(DigitalEventExpression {
                value: self.builder.push(block, ty, kind),
                edge: None,
                assignment: None,
                frame_count: None,
            });
        }
        DigitalWait::Expressions(expressions)
    }
    fn event_expression_reads(&mut self, expression: &Expression, reads: &mut BTreeSet<String>) {
        self.validate_analog_event_reads(expression);
        collect_reads(expression, reads, false);
    }
    fn assignment_event_reads(&mut self, assign: &DigitalAssign, reads: &mut BTreeSet<String>) {
        self.validate_analog_event_reads(&assign.value);
        assignment_reads(assign, reads);
        match &assign.timing {
            Some(TimingControl::Delay(delay)) => self.event_expression_reads(&delay.value, reads),
            Some(TimingControl::Event(event)) => {
                if let Some(count) = &event.repeat {
                    self.event_expression_reads(count, reads);
                }
            }
            None => {}
        }
    }
}

// Storage allocation and the event itself must use the same runtime reads.
// A type query can require elaboration without observing the queried signal.
fn assignment_reads(assign: &DigitalAssign, reads: &mut BTreeSet<String>) {
    collect_reads(&assign.value, reads, false);
    collect_index_reads(&assign.target, reads, false);
}

/// Whether `statement`, or any statement nested in it, satisfies `test`.
pub(super) fn any_statement(
    statement: &DigitalStatement,
    test: &impl Fn(&DigitalStatement) -> bool,
) -> bool {
    if test(statement) {
        return true;
    }
    let nested = |statement: &DigitalStatement| any_statement(statement, test);
    match statement {
        DigitalStatement::Block(block) | DigitalStatement::Fork(block) => {
            block.statements.iter().any(nested)
        }
        DigitalStatement::Conditional(conditional) => {
            nested(&conditional.then_branch)
                || conditional.else_branch.as_deref().is_some_and(nested)
        }
        DigitalStatement::Case(case) => {
            case.items.iter().any(|item| nested(&item.statement))
                || case.default.as_deref().is_some_and(nested)
        }
        DigitalStatement::For(statement) => nested(&statement.body),
        DigitalStatement::While(statement) => nested(&statement.body),
        DigitalStatement::Repeat(statement) => nested(&statement.body),
        DigitalStatement::Forever(statement) => nested(&statement.body),
        DigitalStatement::Timing(timing) => timing.statement.as_deref().is_some_and(nested),
        DigitalStatement::Wait(wait) => wait.statement.as_deref().is_some_and(nested),
        _ => false,
    }
}

/// Whether a body forks (IEEE 1364-2005 section 9.8.2).
/// Whether `statement` calls `$dumpvars`.
pub(super) fn calls_dumpvars(statement: &DigitalStatement) -> bool {
    any_statement(
        statement,
        &|statement| matches!(statement, DigitalStatement::SystemTask(task) if task.name == "$dumpvars"),
    )
}

pub(super) fn contains_fork(statement: &DigitalStatement) -> bool {
    any_statement(statement, &|statement| {
        matches!(statement, DigitalStatement::Fork(_))
    })
}
