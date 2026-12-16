//! Port nets that declare nothing, and the domain what uses them gives them.
//!
//! Verilog-AMS LRM 2.4 Annex F.2.1 resolves the discipline of an undeclared
//! net bottom-up. Its step 4a: "Any net which is used in digital behavioral
//! code shall be considered digital. Any net whose child nets are all digital
//! shall be considered digital (discrete domain), any others shall be
//! considered analog (continuous domain)."
//!
//! So a port that declares nothing is a discrete net when its own module's
//! digital code reads or drives it, as `input in0;` is under `always @(in0)`,
//! and when, in a structural module such as Figure 7-3's `digital_blk`, it
//! only joins discrete ports below it. Either way it is a wire of IEEE
//! 1364-2005 section 12.3.3, not an analog node each digital port it meets
//! would need a connect module to reach. A port an analog block probes or
//! contributes to stays a continuous node, and a port that joins a continuous
//! one below it is continuous (step 4b), so a connect module still converts
//! wherever a discrete port meets it.

use super::digital_walk;
use crate::ast::{
    AnalogStatement, BranchAccess, Connection, DigitalRoutine, EventExpr, Expression, Item, LValue,
    Module, SourceFile, visit_expression,
};
use crate::disciplines::{DisciplineDb, Domain};
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};

/// The deepest instance chain followed; a deeper one, or a recursive one,
/// leaves the port undetermined, as an undeclared port has always been.
const MAX_DEPTH: usize = 256;

/// For each module, its ports that declare no discipline and no storage and
/// resolve to the discrete domain: used by its digital code and by no analog
/// block, or joined only to discrete ports of the instances below it.
pub(super) fn implicitly_discrete_ports(
    source: &SourceFile,
    db: &DisciplineDb,
) -> HashMap<SmolStr, HashSet<SmolStr>> {
    let modules = source_modules(source);
    let mut resolver = Resolver {
        modules: &modules,
        db,
        memo: HashMap::new(),
        digital_parents: Default::default(),
    };
    let mut found: HashMap<SmolStr, HashSet<SmolStr>> = HashMap::new();
    for module in modules.values() {
        let ports = resolver.discrete_ports(module);
        if !ports.is_empty() {
            found.insert(module.name.clone(), ports);
        }
    }
    found
}

/// [`implicitly_discrete_ports`] for one module analyzed again on its own: a
/// specialization of its parameters, or an occurrence of it. `module` stands
/// in for the source's module of its name, whose generate blocks it may have
/// expanded differently; the instances below it resolve as `source` declares
/// them.
pub(super) fn implicitly_discrete_ports_of(
    source: &SourceFile,
    module: &Module,
    db: &DisciplineDb,
) -> HashMap<SmolStr, HashSet<SmolStr>> {
    let mut modules = source_modules(source);
    modules.insert(module.name.as_str(), module);
    let ports = Resolver {
        modules: &modules,
        db,
        memo: HashMap::new(),
        digital_parents: Default::default(),
    }
    .discrete_ports(module);
    if ports.is_empty() {
        HashMap::new()
    } else {
        HashMap::from([(module.name.clone(), ports)])
    }
}

fn source_modules(source: &SourceFile) -> HashMap<&str, &Module> {
    source
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Module(module) => Some((module.name.as_str(), module)),
            _ => None,
        })
        .collect()
}

/// The domain a module's own declarations give `name`: its discipline, or a
/// net or variable declaration of the digital domain.
fn declared_domain(module: &Module, name: &str, db: &DisciplineDb) -> Option<Domain> {
    let discipline_domain = |discipline: &SmolStr| db.get_discipline(discipline).map(|d| d.domain);
    if let Some(domain) = module
        .port_declarations
        .iter()
        .filter(|declaration| declaration.names.iter().any(|port| port == name))
        .find_map(|declaration| declaration.discipline.as_ref().and_then(discipline_domain))
    {
        return Some(domain);
    }
    if let Some(domain) = module
        .nets
        .iter()
        .filter(|net| net.names.iter().any(|net| net == name))
        .find_map(|net| net.discipline.as_ref().and_then(discipline_domain))
    {
        return Some(domain);
    }
    let digital = module
        .digital_nets
        .iter()
        .flat_map(|net| &net.items)
        .chain(
            module
                .digital_variables
                .iter()
                .flat_map(|variable| &variable.items),
        )
        .any(|item| item.name == name);
    digital.then_some(Domain::Discrete)
}

struct Resolver<'a> {
    modules: &'a HashMap<&'a str, &'a Module>,
    db: &'a DisciplineDb,
    memo: HashMap<(SmolStr, SmolStr), Option<Domain>>,
    digital_parents: std::cell::OnceCell<HashMap<SmolStr, bool>>,
}

impl Resolver<'_> {
    /// An otherwise empty leaf may declare only input ports and parameters.
    /// In a digital hierarchy those inputs are implicit wires (IEEE 1364
    /// section 12.3.3), including vectors sized by instance overrides. Keep
    /// uninstantiated stubs and any occurrence with an analog parent unresolved.
    fn digital_input_leaf(&self, module: &Module) -> bool {
        if !module.instances.is_empty()
            || module.port_declarations.is_empty()
            || module.has_digital_content()
            || !module.nets.is_empty()
            || analog_blocks(module).next().is_some()
            || module.port_declarations.iter().any(|port| {
                port.direction != crate::ast::PortDirection::Input || port.discipline.is_some()
            })
        {
            return false;
        }
        let parents = self.digital_parents.get_or_init(|| {
            let mut parents = HashMap::new();
            for parent in self.modules.values() {
                let digital = parent.has_digital_content()
                    && analog_blocks(parent).next().is_none()
                    && parent.nets.is_empty()
                    && parent
                        .port_declarations
                        .iter()
                        .all(|port| port.discipline.is_none());
                for instance in &parent.instances {
                    *parents.entry(instance.module.clone()).or_insert(true) &= digital;
                }
            }
            parents
        });
        parents.get(&module.name).copied().unwrap_or(false)
    }

    /// The ports of `module` that declare no discipline and no storage and
    /// resolve to the discrete domain.
    fn discrete_ports(&mut self, module: &Module) -> HashSet<SmolStr> {
        if self.digital_input_leaf(module) {
            return module
                .port_declarations
                .iter()
                .flat_map(|port| port.names.iter().cloned())
                .collect();
        }
        module
            .ports
            .iter()
            .filter(|port| {
                self.domain(module, &port.name, 0) == Some(Domain::Discrete)
                    && declared_domain(module, &port.name, self.db).is_none()
            })
            .map(|port| port.name.clone())
            .collect()
    }

    /// The domain of port `name` of `module`: declared, or else the one its
    /// uses and the ports it joins below give it. A port that resolves to
    /// neither, or joins a cell this source does not define, is undetermined.
    fn domain(&mut self, module: &Module, name: &str, depth: usize) -> Option<Domain> {
        if let Some(domain) = declared_domain(module, name, self.db) {
            return Some(domain);
        }
        if depth > MAX_DEPTH {
            return None;
        }
        let key = (module.name.clone(), SmolStr::new(name));
        if let Some(domain) = self.memo.get(&key) {
            return *domain;
        }
        // A cycle reads as undetermined while it is being resolved.
        self.memo.insert(key.clone(), None);
        let domain = self.undeclared_domain(module, name, depth);
        self.memo.insert(key, domain);
        domain
    }

    /// [`Self::domain`] for a port its module declares nothing for.
    ///
    /// An analog block's use makes it continuous, and digital code's use
    /// makes it discrete (Annex F.2.1 step 4a's first sentence). Otherwise it
    /// takes the one domain every port it joins below shares, continuous
    /// winning over discrete (step 4b), and is undetermined, an analog node,
    /// where one of them is; one that joins nothing is discrete where the
    /// module has discrete content, which section 12.3.3 makes it a wire of.
    /// In a module with an analog block and no discrete content, a port
    /// neither block uses is left undetermined, the analog node it has always
    /// been.
    fn undeclared_domain(&mut self, module: &Module, name: &str, depth: usize) -> Option<Domain> {
        if analog_node(module, name) {
            return Some(Domain::Continuous);
        }
        if digital_uses(module, name) {
            return Some(Domain::Discrete);
        }
        if analog_blocks(module).next().is_some() && !discrete_content(module, self.db) {
            return None;
        }
        let mut joined = false;
        let mut discrete = true;
        let mut continuous = false;
        for instance in &module.instances {
            let Some(child) = self.modules.get(instance.module.as_str()).copied() else {
                if instance
                    .connections
                    .iter()
                    .any(|connection| names(connection, name))
                {
                    joined = true;
                    discrete = false;
                }
                continue;
            };
            for (index, connection) in instance.connections.iter().enumerate() {
                if !names(connection, name) {
                    continue;
                }
                let port = match connection {
                    Connection::Named { port, .. } => Some(port.clone()),
                    Connection::Ordered { .. } => {
                        child.ports.get(index).map(|port| port.name.clone())
                    }
                };
                joined = true;
                match port.and_then(|port| self.domain(child, &port, depth + 1)) {
                    Some(Domain::Discrete) => {}
                    Some(Domain::Continuous) => continuous = true,
                    None => discrete = false,
                }
            }
        }
        if continuous {
            Some(Domain::Continuous)
        } else if joined {
            discrete.then_some(Domain::Discrete)
        } else {
            discrete_content(module, self.db).then_some(Domain::Discrete)
        }
    }
}

/// Whether the module has the discrete content that makes each port it
/// declares no continuous discipline for a wire: what the module's own
/// digital analysis takes as its cue to run.
fn discrete_content(module: &Module, db: &DisciplineDb) -> bool {
    module.has_digital_content()
        || !module.gate_arrays.is_empty()
        || module
            .nets
            .iter()
            .filter_map(|net| net.discipline.as_ref())
            .chain(
                module
                    .port_declarations
                    .iter()
                    .filter_map(|port| port.discipline.as_ref()),
            )
            .any(|discipline| {
                db.get_discipline(discipline)
                    .is_some_and(|discipline| discipline.domain == Domain::Discrete)
            })
}

/// Whether a connection names a net or selects its bits.
fn names(connection: &Connection, name: &str) -> bool {
    let signal = match connection {
        Connection::Ordered { signal, .. } | Connection::Named { signal, .. } => signal,
    };
    fn contains(expression: &Expression, name: &str) -> bool {
        match expression {
            Expression::Identifier(identifier) => identifier.name == name,
            Expression::ArrayAccess(access) => access.array == name,
            Expression::Digital(crate::ast::DigitalExpr::PartSelect(select)) => select.name == name,
            Expression::ArrayLiteral(concat) if !concat.assignment_pattern => {
                concat.elements.iter().any(|element| match element {
                    crate::ast::ArrayLiteralElement::Value(value) => contains(value, name),
                    crate::ast::ArrayLiteralElement::Replication(_) => false,
                })
            }
            _ => false,
        }
    }
    signal.as_ref().is_some_and(|signal| contains(signal, name))
}

/// Whether `name` is a port its module declares no discipline and no storage
/// for, whose domain [`implicitly_discrete_ports`] decides.
pub(super) fn declares_nothing(module: &Module, name: &str, db: &DisciplineDb) -> bool {
    declared_domain(module, name, db).is_none()
}

/// Whether an analog block of the module uses `name` as a node.
fn analog_node(module: &Module, name: &str) -> bool {
    analog_blocks(module).next().is_some() && analog_touches(module, name)
}

fn analog_blocks(module: &Module) -> impl Iterator<Item = &crate::ast::AnalogBlock> {
    [
        module.analog_block.as_ref(),
        module.analog_initial.as_ref(),
        module.analog_final.as_ref(),
    ]
    .into_iter()
    .flatten()
}

/// Whether the module's digital code reads or drives `name`: a process, a
/// task or function that does not declare the name for itself, a continuous
/// assignment (a gate primitive is one), a gate array's terminal, or a
/// declaration's initial value.
fn digital_uses(module: &Module, name: &str) -> bool {
    let bodies = module
        .digital_processes
        .iter()
        .map(|process| &process.body)
        .chain(
            module
                .digital_routines
                .iter()
                .filter(|routine| !declares(routine, name))
                .map(|routine| &routine.body),
        );
    let mut written = HashSet::new();
    let mut read = false;
    for body in bodies {
        digital_walk::collect_module_writes(body, &mut written);
        digital_walk::visit_scoped_roots(body, &mut |expression, locals| {
            read |= !locals.contains(name) && reads(expression, name);
        });
    }
    if read || written.contains(name) {
        return true;
    }
    let initial_values = module
        .digital_nets
        .iter()
        .flat_map(|net| &net.items)
        .chain(
            module
                .digital_variables
                .iter()
                .flat_map(|variable| &variable.items),
        )
        .filter_map(|item| item.init.as_ref());
    module.continuous_assigns.iter().any(|assignment| {
        assignment
            .target
            .written_names()
            .iter()
            .any(|(target, _)| *target == name)
            || reads(&assignment.value, name)
    }) || module
        .gate_arrays
        .iter()
        .flat_map(|array| &array.terminals)
        .chain(initial_values)
        .any(|expression| reads(expression, name))
}

/// Whether a task or function declares `name` for itself, so that its body
/// naming it names its own argument or local.
fn declares(routine: &DigitalRoutine, name: &str) -> bool {
    routine.name == name
        || routine
            .arguments
            .iter()
            .any(|argument| argument.name == name)
        || routine
            .variables
            .iter()
            .flat_map(|declaration| &declaration.items)
            .any(|item| item.name == name)
        || routine
            .digital_variables
            .iter()
            .flat_map(|declaration| &declaration.items)
            .any(|item| item.name == name)
}

/// Whether an expression reads the signal `name`, whole or a selection of it.
fn reads(expression: &Expression, name: &str) -> bool {
    let mut found = false;
    visit_expression(expression, &mut |expression| {
        found |= match expression {
            Expression::Identifier(identifier) => identifier.name == name,
            Expression::ArrayAccess(access) => access.array == name,
            Expression::Digital(digital) => digital.base_name().is_some_and(|base| base == name),
            _ => false,
        };
    });
    found
}

/// Whether an analog block uses `name` as a node: a branch declared on it, or
/// an access or a contribution that names it.
fn analog_touches(module: &Module, name: &str) -> bool {
    if module
        .branches
        .iter()
        .any(|branch| branch.pos == name || branch.neg == name)
    {
        return true;
    }
    let names_node = |access: &BranchAccess| match access {
        BranchAccess::Nodes { pos, neg, .. } => pos == name || neg.as_deref() == Some(name),
        // A port branch, `I(<p>)`; a declared branch was matched above.
        BranchAccess::Branch { name: branch, .. } => branch == name,
    };
    let mut statements: Vec<&AnalogStatement> = analog_blocks(module)
        .flat_map(|block| &block.statements)
        .collect();
    let mut events: Vec<&EventExpr> = Vec::new();
    let mut expressions: Vec<&Expression> = Vec::new();
    while let Some(statement) = statements.pop() {
        match statement {
            AnalogStatement::Contribution(contribution) => {
                if names_node(&contribution.target) {
                    return true;
                }
                expressions.push(&contribution.value);
            }
            AnalogStatement::IndirectContribution(contribution) => {
                if names_node(&contribution.branch) {
                    return true;
                }
                expressions.extend([&contribution.lhs, &contribution.rhs]);
            }
            AnalogStatement::Conditional(conditional) => {
                expressions.push(&conditional.condition);
                statements.push(&conditional.then_branch);
                statements.extend(conditional.else_branch.as_deref());
            }
            AnalogStatement::Case(case) => {
                expressions.push(&case.expr);
                for item in &case.items {
                    expressions.extend(&item.matches);
                    statements.push(&item.statement);
                }
                statements.extend(case.default.as_deref());
            }
            AnalogStatement::For(statement) => {
                expressions.extend([&statement.init, &statement.condition]);
                expressions.push(&statement.update.value);
                statements.push(&statement.body);
            }
            AnalogStatement::While(statement) => {
                expressions.push(&statement.condition);
                statements.push(&statement.body);
            }
            AnalogStatement::Repeat(statement) => {
                expressions.push(&statement.count);
                statements.push(&statement.body);
            }
            AnalogStatement::Block(block) => {
                expressions.extend(
                    block
                        .variables
                        .iter()
                        .flat_map(|declaration| &declaration.items)
                        .filter_map(|item| item.init.as_ref()),
                );
                statements.extend(&block.statements);
            }
            AnalogStatement::Assignment(assignment) => {
                expressions.push(&assignment.value);
                if let LValue::ArrayAccess {
                    index,
                    additional_indices,
                    ..
                } = &assignment.target
                {
                    expressions.push(index);
                    expressions.extend(additional_indices);
                }
            }
            AnalogStatement::EventControl(event) => {
                events.push(&event.event);
                statements.push(&event.statement);
            }
            AnalogStatement::Call(call) => expressions.extend(&call.args),
            AnalogStatement::Disable(_) | AnalogStatement::Null(_) => {}
        }
    }
    while let Some(event) = events.pop() {
        match event {
            EventExpr::Posedge { signal, .. }
            | EventExpr::Negedge { signal, .. }
            | EventExpr::Change { signal, .. }
            | EventExpr::Cross { signal, .. }
            | EventExpr::Above { signal, .. } => expressions.push(signal),
            EventExpr::Or { left, right, .. } => events.extend([left.as_ref(), right.as_ref()]),
            EventExpr::Timer { .. }
            | EventExpr::InitialStep { .. }
            | EventExpr::FinalStep { .. } => {}
        }
    }
    expressions.into_iter().any(|expression| {
        let mut found = false;
        visit_expression(expression, &mut |expression| {
            if let Expression::BranchAccess(access) = expression {
                found |= names_node(access);
            }
        });
        found
    })
}

#[cfg(test)]
mod tests;
