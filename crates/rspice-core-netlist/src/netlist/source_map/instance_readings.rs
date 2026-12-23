//! What a name means where the instances of a subcircuit take different
//! `.if` branches.
//!
//! One line of a subcircuit is read by all its instances, and each reads a
//! name as the branches it takes define it. The parse says which branches
//! are taken together; this module says which definitions a reader of a line
//! can bind, and gives the environment of each.

use std::ops::RangeInclusive;

use super::{NetlistFunctionDefinition, NetlistSourceMap, NetlistValueSpan, scope_levels};
use crate::abort_signal::NoAbort;
use crate::netlist::ParamContext;
use crate::netlist::optional_names_eq;

/// The `.if` branches of a deck's own source that each instance of a
/// subcircuit decides, and which of them its instances take together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceBranches {
    pub(crate) branches: Vec<BranchLines>,
    pub(crate) readings: Vec<InstanceReading>,
}

impl InstanceBranches {
    /// Whether every line of the deck means one thing to all its readers.
    pub fn is_empty(&self) -> bool {
        self.branches.is_empty()
    }

    /// The branches `line` is in, outermost first, by their number.
    fn around(&self, line: usize) -> impl Iterator<Item = usize> {
        let branches = self.branches.iter().enumerate();
        branches
            .filter(move |(_, branch)| branch.lines.contains(&line))
            .map(|(number, _)| number)
    }

    /// Whether an instance can take the branches of both lines.
    fn together(&self, line: usize, other: usize) -> bool {
        self.around(line).all(|one| {
            self.around(other)
                .all(|two| one == two || self.branches[one].block != self.branches[two].block)
        })
    }

    /// Whether whoever reads `line` and `with` reads `other` as well.
    fn implied(&self, other: usize, line: usize, with: usize) -> bool {
        self.around(other).all(|branch| {
            self.around(line)
                .chain(self.around(with))
                .any(|b| b == branch)
        })
    }
}

/// One branch, by the lines between the directives around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BranchLines {
    /// The number of its `.if` block, of which an instance takes one branch
    /// at most.
    pub(crate) block: usize,
    pub(crate) lines: RangeInclusive<usize>,
}

/// The branches one instance or more of a subcircuit takes, with those the
/// instances around it take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstanceReading {
    /// The subcircuit, named as the source's scopes are.
    pub(crate) subcircuit: String,
    /// Numbers in [`InstanceBranches::branches`].
    pub(crate) taken: Vec<usize>,
}

/// What the readers of a line make of an expression on it.
#[derive(Debug)]
pub enum LineReading {
    /// All read the same: the environment they evaluate it in.
    Alike(Box<ParamContext>),
    /// One name it depends on has several definitions, on `lines`.
    ByDefinition {
        lines: Vec<usize>,
        /// The environment each definition gives, in the order of `lines`;
        /// empty when the deck does not say which are read.
        contexts: Vec<ParamContext>,
    },
    /// Several such names, so that no list of values would say which go
    /// together.
    ByInstance,
}

/// Who reads a line.
enum Readers<'a> {
    /// Instances that take these branches.
    Known(Vec<&'a InstanceReading>),
    /// The deck has no instance of the subcircuit, or not every instance
    /// could be expanded: any branches that can be taken together.
    Unknown,
}

/// A definition a name can be bound to.
#[derive(Clone, Copy)]
enum Definition<'a> {
    Parameter(&'a NetlistValueSpan),
    Function(&'a NetlistFunctionDefinition),
}

impl<'a> Definition<'a> {
    fn line(self) -> usize {
        match self {
            Self::Parameter(span) => span.line,
            Self::Function(function) => function.line,
        }
    }

    fn scope(self) -> Option<&'a str> {
        match self {
            Self::Parameter(span) => span.scope.as_deref(),
            Self::Function(function) => function.scope.as_deref(),
        }
    }

    fn is(self, other: Self) -> bool {
        match (self, other) {
            (Self::Parameter(one), Self::Parameter(two)) => std::ptr::eq(one, two),
            (Self::Function(one), Self::Function(two)) => std::ptr::eq(one, two),
            _ => false,
        }
    }
}

/// A name an expression depends on, with every definition its readers bind.
struct Dependency<'a> {
    name: String,
    is_function: bool,
    scope: Option<&'a str>,
    definitions: Vec<Definition<'a>>,
}

impl NetlistSourceMap {
    /// The definitions of the parameter `name` that the readers of `line`,
    /// inside `scope`, bind, in source order: one, unless the instances of
    /// the subcircuit around it take `.if` branches that define it
    /// differently.
    pub fn param_definitions_for(
        &self,
        name: &str,
        scope: Option<&str>,
        line: usize,
    ) -> Vec<&NetlistValueSpan> {
        let readers = self.readers_of(scope, line);
        self.definitions(name, false, scope, line, &readers)
            .into_iter()
            .filter_map(|definition| match definition {
                Definition::Parameter(span) => Some(span),
                Definition::Function(_) => None,
            })
            .collect()
    }

    /// What the readers of `line`, inside `scope`, make of `expression`.
    pub fn line_reading(&self, expression: &str, scope: Option<&str>, line: usize) -> LineReading {
        if self.instance_branches.is_empty() {
            return LineReading::Alike(Box::new(self.param_context_in(scope)));
        }
        let readers = self.readers_of(scope, line);
        let dependencies = self.dependencies(expression, scope, line, &readers);
        let mut varying = dependencies
            .iter()
            .filter(|dependency| dependency.definitions.len() > 1);
        let context = |wanted: Option<(&Dependency<'_>, Definition<'_>)>| match &readers {
            Readers::Known(readings) => {
                // An instance for which another of the names is undefined
                // is refused, so one that has them all speaks for the rest.
                let binds = |reading: &InstanceReading| {
                    wanted.is_none_or(|(dependency, wanted)| {
                        self.bound(dependency, reading)
                            .is_some_and(|bound| bound.is(wanted))
                    })
                };
                let complete = |reading: &InstanceReading| {
                    dependencies.iter().all(|dependency| {
                        dependency.definitions.is_empty()
                            || self.bound(dependency, reading).is_some()
                    })
                };
                let reading = readings
                    .iter()
                    .find(|reading| binds(reading) && complete(reading))
                    .or_else(|| readings.iter().find(|reading| binds(reading)));
                self.param_context_of(scope, &|at| {
                    reading.is_none_or(|reading| self.reads(reading, at))
                })
            }
            Readers::Unknown => {
                self.param_context_of(scope, &|at| self.instance_branches.together(at, line))
            }
        };
        match (varying.next(), varying.next()) {
            (None, _) => LineReading::Alike(Box::new(context(None))),
            (Some(dependency), None) => {
                let mut lines = dependency
                    .definitions
                    .iter()
                    .map(|definition| definition.line())
                    .collect::<Vec<_>>();
                lines.dedup();
                let contexts = match readers {
                    Readers::Known(_) => dependency
                        .definitions
                        .iter()
                        .map(|definition| context(Some((dependency, *definition))))
                        .collect(),
                    Readers::Unknown => Vec::new(),
                };
                LineReading::ByDefinition { lines, contexts }
            }
            (Some(_), Some(_)) => LineReading::ByInstance,
        }
    }

    fn readers_of(&self, scope: Option<&str>, line: usize) -> Readers<'_> {
        let branches = &self.instance_branches;
        let Some(scope) = scope else {
            return Readers::Unknown;
        };
        let readings = branches
            .readings
            .iter()
            .filter(|reading| {
                reading.subcircuit.eq_ignore_ascii_case(scope) && self.reads(reading, line)
            })
            .collect::<Vec<_>>();
        if readings.is_empty() {
            Readers::Unknown
        } else {
            Readers::Known(readings)
        }
    }

    /// Whether `reading` takes every branch `line` is in.
    fn reads(&self, reading: &InstanceReading, line: usize) -> bool {
        self.instance_branches
            .around(line)
            .all(|branch| reading.taken.contains(&branch))
    }

    /// Every definition of `name`, a function's when `is_function`, that a
    /// reader of `line` inside `scope` can bind.
    fn definitions(
        &self,
        name: &str,
        is_function: bool,
        scope: Option<&str>,
        line: usize,
        readers: &Readers<'_>,
    ) -> Vec<Definition<'_>> {
        let mut found: Vec<Definition<'_>> = Vec::new();
        match readers {
            Readers::Known(readings) => {
                for reading in readings {
                    let bound =
                        self.innermost(name, is_function, scope, &|at| self.reads(reading, at));
                    if let Some(bound) = bound
                        && !found.iter().any(|known| known.is(bound))
                    {
                        found.push(bound);
                    }
                }
            }
            Readers::Unknown => {
                let branches = &self.instance_branches;
                for level in scope_levels(scope).into_iter().rev() {
                    let mut written = self.written_in(level, name, is_function);
                    written.retain(|definition| branches.together(definition.line(), line));
                    let mut surely = false;
                    for (at, definition) in written.iter().enumerate() {
                        surely |= branches.implied(definition.line(), line, line);
                        let superseded = written[at + 1..]
                            .iter()
                            .any(|later| branches.implied(later.line(), definition.line(), line));
                        if !superseded {
                            found.push(*definition);
                        }
                    }
                    if surely {
                        break;
                    }
                }
            }
        }
        found.sort_by_key(|definition| definition.line());
        found
    }

    /// The definition `reading` binds the name of `dependency` to.
    fn bound<'a>(
        &'a self,
        dependency: &Dependency<'_>,
        reading: &InstanceReading,
    ) -> Option<Definition<'a>> {
        self.innermost(
            &dependency.name,
            dependency.is_function,
            dependency.scope,
            &|at| self.reads(reading, at),
        )
    }

    /// The last definition of `name` on a line `reads` picks, in the
    /// innermost scope around `scope` that has one.
    fn innermost(
        &self,
        name: &str,
        is_function: bool,
        scope: Option<&str>,
        reads: &dyn Fn(usize) -> bool,
    ) -> Option<Definition<'_>> {
        scope_levels(scope).into_iter().rev().find_map(|level| {
            let mut written = self.written_in(level, name, is_function);
            written.retain(|definition| reads(definition.line()));
            let policy = crate::netlist::ParameterRedefinitionPolicy::default();
            let binding = policy.binding_definition(written.len());
            written.get(binding).copied()
        })
    }

    /// The definitions of `name` the parser reads directly in `level`, in
    /// source order.
    fn written_in(
        &self,
        level: Option<&str>,
        name: &str,
        is_function: bool,
    ) -> Vec<Definition<'_>> {
        if is_function {
            let functions = self.functions.iter().filter(|function| {
                optional_names_eq(function.scope.as_deref(), level)
                    && function.name.eq_ignore_ascii_case(name)
            });
            functions.map(Definition::Function).collect()
        } else {
            let parameters = self
                .param_definitions_in(level)
                .filter(|span| span.name.eq_ignore_ascii_case(name));
            parameters.map(Definition::Parameter).collect()
        }
    }

    /// Every name `expression` reads, itself and through the definitions of
    /// the names it reads.
    fn dependencies<'a>(
        &'a self,
        expression: &str,
        scope: Option<&'a str>,
        line: usize,
        readers: &Readers<'_>,
    ) -> Vec<Dependency<'a>> {
        let mut found: Vec<Dependency<'a>> = Vec::new();
        let mut pending = names_in(expression, scope);
        while let Some((name, is_function, scope)) = pending.pop() {
            let known = found.iter().any(|dependency| {
                dependency.is_function == is_function
                    && dependency.scope == scope
                    && dependency.name.eq_ignore_ascii_case(&name)
            });
            if known {
                continue;
            }
            let definitions = self.definitions(&name, is_function, scope, line, readers);
            for definition in &definitions {
                match definition {
                    Definition::Parameter(span) => {
                        pending.extend(names_in(&span.expression, definition.scope()));
                    }
                    Definition::Function(function) => pending.extend(
                        names_in(&function.body, definition.scope())
                            .into_iter()
                            .filter(|(name, is_function, _)| {
                                *is_function
                                    || !function
                                        .arguments
                                        .iter()
                                        .any(|argument| argument.eq_ignore_ascii_case(name))
                            }),
                    ),
                }
            }
            found.push(Dependency {
                name,
                is_function,
                scope,
                definitions,
            });
        }
        found
    }
}

/// The names `expression`, written in `scope`, reads itself, each with
/// whether it is called.
fn names_in<'a>(expression: &str, scope: Option<&'a str>) -> Vec<(String, bool, Option<&'a str>)> {
    let mut names = Vec::new();
    // Text that is no expression reads nothing; evaluating it says why.
    let _ = ParamContext::new().expression_reads_with_abort(
        expression,
        |name, is_call| {
            names.push((name.to_owned(), is_call, scope));
            false
        },
        &NoAbort,
    );
    names
}
