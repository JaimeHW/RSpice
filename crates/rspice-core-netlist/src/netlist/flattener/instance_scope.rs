//! The parameters one instance of a subcircuit has, worked out as the cards
//! of its body are added.
//!
//! A body without `.if` blocks is added whole, and each of its parameters is
//! evaluated once, the subcircuit's defaults first. The cards of a branch an
//! instance takes add to what stands or replace it, and then only what they
//! define and what reads it is evaluated. A value that was drawn at random is
//! drawn once: evaluated again, its expression reads the same draws, so that
//! the conditions and the circuit have one value.

use std::ops::Range;

use rspice_core_base::statistical_draws::{self, DrawKind, DrawOwner};
use rustc_hash::{FxHashMap, FxHashSet};

use super::super::expr::BehavioralPreparationError;
use super::super::{
    BodyCards, ParamContext, ParameterRedefinitionPolicy, ParametricValue, ParseError,
    ParseWithAbortError, RandomState, SubcircuitDef, UnresolvedSubcircuitParameterError,
    ensure_parse_not_aborted, poll_parse_abort,
};
use super::{
    NumericParameterBinding, ResolvedParams, prepare_runtime_parameter_expression,
    resolve_numeric_expression_binding, resolve_numeric_parameter_binding,
    resolve_subcircuit_instance_params,
};
use crate::abort_signal::AbortSignal;
use crate::config::ExpressionDialect;

/// The X line whose values a scope is built from.
#[derive(Clone, Copy)]
pub(super) struct InstanceLine<'a> {
    pub(super) name: &'a str,
    /// The name with those of the instances that hold it.
    pub(super) path: &'a str,
    pub(super) params: &'a [(String, ParametricValue)],
    /// What the `.model` card the line names gives the subcircuit in place of
    /// its own defaults, if it names one.
    pub(super) card: Option<&'a ResolvedParams>,
}

/// The scope of one instance, over the cards added so far.
pub(super) struct InstanceScope<'a, 'b> {
    subckt: &'a SubcircuitDef,
    line: InstanceLine<'b>,
    random: &'b RandomState,
    abort: &'b dyn AbortSignal,
    scope: ParamContext,
    /// The names the X line sets, which no card of the subcircuit changes.
    /// Every name here is in upper case.
    on_line: FxHashSet<String>,
    /// Every name the cards define, and the expression that does if one does.
    /// Kept for a divided body.
    defined: FxHashMap<String, Option<usize>>,
    /// Every expression, the defaults first and then in the order added.
    definitions: Vec<Definition<'a>>,
    /// The expressions without a value that wait for the name of each entry.
    waiting: FxHashMap<String, Vec<usize>>,
    /// Those without a value for another reason.
    failing: Vec<usize>,
    /// What each expression reads, once a name that has a value changed.
    readers: Option<Readers>,
}

/// A parameter defined by an expression.
struct Definition<'a> {
    name: &'a str,
    expression: &'a str,
    /// Whether the `.SUBCKT` line defines it. The defaults are evaluated
    /// ahead of the body's expressions, except those that read one.
    is_default: bool,
    /// The uniforms the value took from the random stream.
    drew: Range<u64>,
    /// The value it replaces, when the expression reads its own name.
    replaces: Option<NumericParameterBinding>,
    state: State,
}

enum State {
    HasValue,
    /// Not evaluated yet, or not possible to evaluate because of the error.
    NoValue(Option<ParseError>),
    /// A later card defines the name.
    Replaced,
}

impl<'a> Definition<'a> {
    fn of((name, expression): &'a (String, String), is_default: bool) -> Self {
        Self {
            name,
            expression,
            is_default,
            drew: 0..0,
            replaces: None,
            state: State::NoValue(None),
        }
    }

    fn is_replaced(&self) -> bool {
        matches!(self.state, State::Replaced)
    }
}

/// The expressions that read each name, which may include some that no
/// longer do.
#[derive(Default)]
struct Readers {
    parameters: FxHashMap<String, Vec<usize>>,
    /// The expressions that call each function, themselves or through others.
    functions: FxHashMap<String, Vec<usize>>,
}

impl<'a, 'b> InstanceScope<'a, 'b> {
    /// The scope of the instance `line` stands for, over the defaults of
    /// `subckt` and `cards`, the first of its body.
    pub(super) fn new(
        subckt: &'a SubcircuitDef,
        cards: &'a BodyCards,
        line: InstanceLine<'b>,
        caller: &ParamContext,
        random: &'b RandomState,
        abort: &'b dyn AbortSignal,
    ) -> Result<Self, ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        let (numbers, strings, expressions) = resolve_subcircuit_instance_params(
            subckt,
            line.path,
            caller,
            line.params,
            random,
            abort,
        )?;
        // The X-line arguments above belong to the caller. Only after
        // binding them do we enter the definition for defaults and body.
        let mut scope = caller.clone();
        let _suffixes = subckt.body.reading.and_then(|reading| {
            reading.install(&mut scope);
            reading.number_scope()
        });
        scope.adopt_random(random);

        let upper = |name: &str| name.to_ascii_uppercase();
        let on_line = (line.params.iter().map(|(name, _)| upper(name))).collect::<FxHashSet<_>>();
        let nothing = ResolvedParams::default();
        let (card_numbers, card_strings, card_expressions) = line.card.unwrap_or(&nothing);
        let on_card = (card_numbers.iter().map(|(name, _)| name))
            .chain(card_strings.iter().map(|(name, _)| name))
            .chain(card_expressions.iter().map(|(name, _)| name))
            .map(|name| upper(name))
            .collect::<FxHashSet<_>>();
        let defaults = subckt.params.iter().map(|(name, _)| name);
        let defaults = defaults
            .chain(subckt.expr_params.iter().map(|(name, _)| name))
            .chain(subckt.string_params.iter().map(|(name, _)| name))
            .map(|name| upper(name))
            .collect::<FxHashSet<_>>();
        let in_body = cards.parameter_names().map(upper).collect::<FxHashSet<_>>();
        let use_first =
            scope.parameter_redefinition_policy() == ParameterRedefinitionPolicy::UseFirst;
        let default_counts = |name: &str| use_first || !in_body.contains(&upper(name));
        let body_counts = |name: &str| !use_first || !defaults.contains(&upper(name));

        // Defaults, body definitions and the X line introduce bindings of
        // their own. What depends on statistics is marked as it is resolved.
        for name in defaults.iter().chain(&in_body).chain(&on_line) {
            scope.shadow_spectre_statistical_parameter(name);
        }

        for (name, value) in &subckt.params {
            scope.set(name, *value);
        }
        for (name, value) in &subckt.string_params {
            scope.set_string(name, value.clone());
        }
        for (name, binding) in card_numbers {
            binding.bind(name, &mut scope);
        }
        for (name, value) in card_strings {
            scope.set_string(name, value.clone());
        }
        for (name, value) in cards.params.iter().filter(|(name, _)| body_counts(name)) {
            scope.set(name, *value);
        }
        for (name, value) in &cards.string_params {
            if body_counts(name) {
                scope.set_string(name, value.clone());
            }
        }
        for function in &cards.functions {
            scope.import_function(function.clone());
        }

        for (name, value) in strings {
            scope.set_string(&name, value);
        }
        for (name, binding) in numbers {
            binding.bind(&name, &mut scope);
        }
        let on_card_alone = (card_expressions.iter())
            .filter(|(name, _)| default_counts(name) && !on_line.contains(&upper(name)));
        for (name, expression) in on_card_alone.cloned().chain(expressions) {
            if scope.expression_references_spectre_statistics(&expression) {
                scope.mark_spectre_statistical_parameter(&name);
            }
            scope.define_parameter_expression(&name, expression, None);
        }

        let mut built = Self {
            subckt,
            line,
            random,
            abort,
            scope,
            on_line,
            defined: FxHashMap::default(),
            definitions: Vec::new(),
            waiting: FxHashMap::default(),
            failing: Vec::new(),
            readers: None,
        };
        let definitions = subckt
            .expr_params
            .iter()
            .filter(|(name, _)| default_counts(name) && !on_card.contains(&upper(name)))
            .map(|definition| Definition::of(definition, true));
        let mut definitions = definitions.collect::<Vec<_>>();
        let body = cards
            .expr_params
            .iter()
            .filter(|(name, _)| body_counts(name));
        definitions.extend(body.map(|definition| Definition::of(definition, false)));
        definitions.retain(|definition| !built.on_line.contains(&upper(definition.name)));
        built.definitions = definitions;
        if subckt.body.has_blocks() {
            let names = defaults.into_iter().chain(in_body);
            built.defined = names.map(|name| (name, None)).collect();
            for (id, definition) in built.definitions.iter().enumerate() {
                built.defined.insert(upper(definition.name), Some(id));
            }
        }
        let first_of_body = built
            .definitions
            .iter()
            .position(|definition| !definition.is_default)
            .unwrap_or(built.definitions.len());
        let after_body = built.defaults_after_the_body(first_of_body)?;
        let ahead = (0..first_of_body).filter(|id| !after_body.contains(id));
        built.settle(ahead.collect())?;
        for &id in &after_body {
            built.scope.forget_parameter(built.definitions[id].name);
        }
        built.settle((first_of_body..built.definitions.len()).collect())?;
        built.settle(after_body)?;
        Ok(built)
    }

    /// Those of the first `count` definitions, the defaults, that read a name
    /// an expression of the body defines and that has another value until
    /// then. A default that this expression reads in turn takes that value.
    fn defaults_after_the_body(&mut self, count: usize) -> Result<Vec<usize>, ParseWithAbortError> {
        let mut after = Vec::new();
        let in_body = self.definitions[count..].iter();
        let mut later = in_body
            .filter(|definition| self.scope.gives_value(definition.name))
            .map(|definition| definition.name.to_ascii_uppercase())
            .collect::<FxHashSet<_>>();
        if later.is_empty() {
            return Ok(after);
        }
        for id in 0..count {
            let name = self.definitions[id].name.to_ascii_uppercase();
            if self.reads(self.definitions[id].expression, |read, is_call| {
                !is_call && later.contains(&read.to_ascii_uppercase())
            })? && !self.readers_of(vec![name.clone()], &[])?.contains(&id)
            {
                later.insert(name);
                after.push(id);
            }
        }
        Ok(after)
    }

    /// Add `cards`, which follow all those added so far.
    pub(super) fn add(&mut self, cards: &'a BodyCards) -> Result<(), ParseWithAbortError> {
        if !cards.defines_values() {
            return Ok(());
        }
        let values = cards.params.iter().filter(|(name, _)| self.admits(name));
        let values = values.collect::<Vec<_>>();
        let strings = cards
            .string_params
            .iter()
            .filter(|(name, _)| self.admits(name));
        let strings = strings.collect::<Vec<_>>();
        let expressions = cards
            .expr_params
            .iter()
            .filter(|(name, _)| self.admits(name));
        let mut expressions = expressions
            .map(|definition| Definition::of(definition, false))
            .collect::<Vec<_>>();
        for definition in &mut expressions {
            definition.replaces = self.replaced_value(definition)?;
        }

        let constants = values.iter().map(|(name, _)| name);
        let constants = constants.chain(strings.iter().map(|(name, _)| name));
        let set = constants
            .map(|name| name.to_ascii_uppercase())
            .chain(
                expressions
                    .iter()
                    .map(|definition| definition.name.to_ascii_uppercase()),
            )
            .collect::<Vec<_>>();
        for name in &set {
            if let Some(Some(earlier)) = self.defined.insert(name.clone(), None) {
                self.definitions[earlier].state = State::Replaced;
                self.forget_draws(earlier);
            }
        }
        let changed = set.iter().filter(|name| self.scope.gives_value(name));
        let changed = changed.cloned().collect::<Vec<_>>();
        let functions = cards
            .functions
            .iter()
            .map(|function| function.name.as_str());
        let redefined = functions
            .filter(|name| self.scope.has_function(name))
            .collect::<Vec<_>>();
        let stale = self.readers_of(changed, &redefined)?;

        for definition in &expressions {
            self.scope.forget_parameter(definition.name);
        }
        for &id in &stale {
            self.scope.forget_parameter(self.definitions[id].name);
            self.definitions[id].state = State::NoValue(None);
            self.forget_draws(id);
        }
        for function in &cards.functions {
            self.scope.import_function(function.clone());
        }
        for (name, value) in values {
            self.scope.shadow_spectre_statistical_parameter(name);
            self.scope.set(name, *value);
        }
        for (name, value) in strings {
            self.scope.shadow_spectre_statistical_parameter(name);
            self.scope.set_string(name, value.clone());
        }

        let first_new = self.definitions.len();
        self.definitions.extend(expressions);
        for id in first_new..self.definitions.len() {
            let name = self.definitions[id].name.to_ascii_uppercase();
            self.defined.insert(name, Some(id));
        }
        // A function defined here can be what an expression that has no value
        // calls, and what those that now call another read is not known yet.
        let mut again = std::mem::take(&mut self.failing);
        again.extend(stale);
        self.note_reads(
            again
                .iter()
                .copied()
                .chain(first_new..self.definitions.len()),
        )?;
        // What waits for a name an expression defines is evaluated once that
        // expression is.
        for name in set {
            if self.scope.gives_value(&name)
                && let Some(released) = self.waiting.remove(&name)
            {
                again.extend(released);
            }
        }
        again.sort_unstable();
        again.dedup();
        again.retain(|&id| !self.definitions[id].is_replaced());
        again.extend(first_new..self.definitions.len());
        self.settle(again)
    }

    /// The scope over all the cards added.
    pub(super) fn finish(self) -> Result<ParamContext, ParseWithAbortError> {
        self.refuse_missing()?;
        Ok(self.scope)
    }

    /// What the instance's cards read so far.
    pub(super) fn so_far(&self) -> &ParamContext {
        &self.scope
    }

    /// Why the parameter `name`, which a card defines, has no value.
    pub(super) fn why_missing(&self, name: &str) -> Option<ParseError> {
        let id = (*self.defined.get(&name.to_ascii_uppercase())?)?;
        self.refusal(&self.definitions[id])
    }

    /// Whether a further definition of `name` counts.
    fn admits(&self, name: &str) -> bool {
        let name = name.to_ascii_uppercase();
        !self.on_line.contains(&name)
            && (self.scope.parameter_redefinition_policy() != ParameterRedefinitionPolicy::UseFirst
                || !self.defined.contains_key(&name))
    }

    /// The value the name `definition` defines has until then, when its
    /// expression reads that name.
    fn replaced_value(
        &self,
        definition: &Definition<'_>,
    ) -> Result<Option<NumericParameterBinding>, ParseWithAbortError> {
        let name = definition.name;
        if self.scope.get_parameter_expression(name).is_some()
            || !self.scope.has_any_parameter_binding(name)
            || !self.reads(definition.expression, |read, is_call| {
                !is_call && read.eq_ignore_ascii_case(name)
            })?
        {
            return Ok(None);
        }
        let value = ParametricValue::Expression(name.to_owned());
        match resolve_numeric_parameter_binding(&value, &self.scope, self.random, self.abort) {
            Err(ParseWithAbortError::Aborted) => Err(ParseWithAbortError::Aborted),
            value => Ok(value.ok()),
        }
    }

    /// Whether `matches` picks a name `expression` reads; nothing is read by
    /// one that is not an expression.
    fn reads(
        &self,
        expression: &str,
        matches: impl FnMut(&str, bool) -> bool,
    ) -> Result<bool, ParseWithAbortError> {
        let reads = self
            .scope
            .expression_reads_with_abort(expression, matches, self.abort);
        match reads {
            Ok(reads) => Ok(reads),
            Err(BehavioralPreparationError::Aborted) => Err(ParseWithAbortError::Aborted),
            Err(BehavioralPreparationError::Semantic(_)) => Ok(false),
        }
    }

    /// The expressions whose values follow the parameters `changed` or call
    /// one of `functions`, in the order written.
    fn readers_of(
        &mut self,
        mut changed: Vec<String>,
        functions: &[&str],
    ) -> Result<Vec<usize>, ParseWithAbortError> {
        if changed.is_empty() && functions.is_empty() {
            return Ok(Vec::new());
        }
        if self.readers.is_none() {
            self.readers = Some(Readers::default());
            self.note_reads(0..self.definitions.len())?;
        }
        let readers = self.readers.as_ref().expect("filled above");
        let mut found = FxHashSet::default();
        let mut follow = |id: usize, changed: &mut Vec<String>| {
            let definition: &Definition<'_> = &self.definitions[id];
            if !definition.is_replaced() && found.insert(id) {
                changed.push(definition.name.to_ascii_uppercase());
            }
        };
        for name in functions {
            let callers = readers.functions.get(&name.to_ascii_uppercase());
            for &id in callers.into_iter().flatten() {
                follow(id, &mut changed);
            }
        }
        while let Some(name) = changed.pop() {
            for name in ParamContext::names_following(&name) {
                for &id in readers.parameters.get(name).into_iter().flatten() {
                    follow(id, &mut changed);
                }
            }
        }
        let mut found = found.into_iter().collect::<Vec<_>>();
        found.sort_unstable();
        Ok(found)
    }

    /// Note what each of the expressions `ids` reads, if that is kept.
    fn note_reads(
        &mut self,
        ids: impl IntoIterator<Item = usize>,
    ) -> Result<(), ParseWithAbortError> {
        let Some(mut readers) = self.readers.take() else {
            return Ok(());
        };
        for (at, id) in ids.into_iter().enumerate() {
            poll_parse_abort(self.abort, at)?;
            self.reads(self.definitions[id].expression, |name, is_call| {
                let kind = if is_call {
                    &mut readers.functions
                } else {
                    &mut readers.parameters
                };
                let readers = kind.entry(name.to_ascii_uppercase()).or_default();
                if readers.last() != Some(&id) {
                    readers.push(id);
                }
                false
            })?;
        }
        self.readers = Some(readers);
        Ok(())
    }

    /// Evaluate the expressions `ids`, each once what it reads has a value,
    /// and those that waited for one of them.
    fn settle(&mut self, ids: Vec<usize>) -> Result<(), ParseWithAbortError> {
        ensure_parse_not_aborted(self.abort)?;
        let mut pending = ids;
        while !pending.is_empty() {
            ensure_parse_not_aborted(self.abort)?;
            let tried = pending.len();
            let mut missing = Vec::new();
            let mut released = Vec::new();
            for (at, id) in pending.into_iter().enumerate() {
                poll_parse_abort(self.abort, at)?;
                match self.evaluate(id) {
                    Ok(()) => {
                        self.definitions[id].state = State::HasValue;
                        if !self.waiting.is_empty() {
                            let name = self.definitions[id].name.to_ascii_uppercase();
                            released.extend(self.waiting.remove(&name).unwrap_or_default());
                        }
                    }
                    Err(ParseWithAbortError::Aborted) => return Err(ParseWithAbortError::Aborted),
                    Err(ParseWithAbortError::Parse(error)) => {
                        self.definitions[id].state = State::NoValue(Some(error));
                        missing.push(id);
                    }
                }
            }
            released.retain(|&id| matches!(self.definitions[id].state, State::NoValue(_)));
            if missing.len() == tried && released.is_empty() {
                self.leave_without_value(missing);
                return Ok(());
            }
            missing.extend(released);
            pending = missing;
        }
        Ok(())
    }

    /// Leave the expressions `ids`, none of which can be evaluated, for what
    /// a later card may define.
    fn leave_without_value(&mut self, ids: Vec<usize>) {
        for &id in &ids {
            self.scope.forget_parameter(self.definitions[id].name);
        }
        for id in ids {
            match &self.definitions[id].state {
                State::NoValue(Some(ParseError::UndefinedParameter(name)))
                    if !self.scope.gives_value(name) =>
                {
                    let waiting = self.waiting.entry(name.to_ascii_uppercase());
                    waiting.or_default().push(id);
                }
                _ => self.failing.push(id),
            }
        }
    }

    /// Give the name the expression `id` defines its value.
    fn evaluate(&mut self, id: usize) -> Result<(), ParseWithAbortError> {
        let apart = self.scope.random_value_statement_begin();
        let evaluated = self.evaluate_definition(id);
        if let Some(apart) = apart {
            apart.end_apart();
        }
        evaluated
    }

    fn evaluate_definition(&mut self, id: usize) -> Result<(), ParseWithAbortError> {
        let Definition {
            name, expression, ..
        } = self.definitions[id];
        if self
            .scope
            .expression_references_spectre_statistics(expression)
        {
            self.scope
                .define_parameter_expression(name, expression, None);
            self.scope.mark_spectre_statistical_parameter(name);
            return Ok(());
        }
        if self.scope.expression_dialect() == ExpressionDialect::Xyce
            && prepare_runtime_parameter_expression(name, expression, &self.scope, self.abort)?
                .is_some()
        {
            self.scope
                .define_parameter_expression(name, expression, None);
            return Ok(());
        }
        let replaces = self.definitions[id].replaces.clone();
        if let Some(replaced) = &replaces {
            replaced.bind(name, &mut self.scope);
        }
        let value = self.value_of(id);
        match &value {
            Ok(value) => value.bind(name, &mut self.scope),
            Err(_) if replaces.is_some() => self.scope.forget_parameter(name),
            Err(_) => {}
        }
        value.map(|_| ())
    }

    /// Evaluate the expression `id`, with the draws it made before if it made
    /// any and needs no more of them.
    fn value_of(&mut self, id: usize) -> Result<NumericParameterBinding, ParseWithAbortError> {
        let definition = &self.definitions[id];
        let evaluate = || -> Result<_, ParseWithAbortError> {
            let label =
                statistical_draws::label(self.draws_owner(), definition.name, DrawKind::Mismatch);
            let value = resolve_numeric_expression_binding(
                definition.expression,
                &self.scope,
                self.random,
                self.abort,
            )?;
            Ok((value, label))
        };
        let unused = self.random.position();
        let mut drew = definition.drew.clone();
        let mut evaluated = None;
        if !drew.is_empty() {
            self.random.restart_at(drew.start);
            let again = evaluate();
            let is_enough = self.random.position() <= drew.end;
            self.random.restart_at(unused);
            if again.is_err() || is_enough {
                evaluated = Some(again?);
            }
        }
        let (value, label) = match evaluated {
            Some(evaluated) => evaluated,
            None => {
                let evaluated = evaluate()?;
                drew = unused..self.random.position();
                evaluated
            }
        };
        if let Some(label) = label {
            label.commit();
        }
        self.definitions[id].drew = drew;
        Ok(value)
    }

    fn draws_owner(&self) -> DrawOwner {
        DrawOwner::Instance(self.line.path.to_owned())
    }

    /// Take back the record of what the expression `id` drew, whose value is
    /// about to be another.
    fn forget_draws(&self, id: usize) {
        let definition = &self.definitions[id];
        if !definition.drew.is_empty() {
            statistical_draws::forget(&self.draws_owner(), definition.name);
        }
    }

    fn refuse_missing(&self) -> Result<(), ParseWithAbortError> {
        let refusal = self.definitions.iter().find_map(|each| self.refusal(each));
        refusal.map_or(Ok(()), |error| Err(error.into()))
    }

    /// The names of the parameters that wait for each other, if `definition`
    /// is one of them or waits for one.
    fn waiting_for_each_other(&self, definition: &Definition<'_>) -> Option<Vec<String>> {
        let mut followed = Vec::new();
        let mut name = definition.name;
        loop {
            let next = self
                .definitions
                .iter()
                .find(|each| !each.is_replaced() && each.name.eq_ignore_ascii_case(name))?;
            let State::NoValue(Some(ParseError::UndefinedParameter(missing))) = &next.state else {
                return None;
            };
            followed.push(next.name.to_ascii_uppercase());
            let met = |each: &String| each.eq_ignore_ascii_case(missing);
            if let Some(first) = followed.iter().position(met) {
                let circle = followed.split_off(first);
                return (circle.len() > 1).then_some(circle);
            }
            name = missing;
        }
    }

    /// The refusal of `definition`, if it has no value.
    fn refusal(&self, definition: &Definition<'_>) -> Option<ParseError> {
        let State::NoValue(Some(cause)) = &definition.state else {
            return None;
        };
        let missing_dependency = match cause {
            ParseError::UndefinedParameter(name) => Some(name.to_ascii_uppercase()),
            _ => None,
        };
        let reason = match self.waiting_for_each_other(definition).as_deref() {
            Some([names @ .., last]) => {
                format!("{} and {last} depend on each other", names.join(", "))
            }
            _ => cause.to_string(),
        };
        let InstanceLine { name, path, .. } = self.line;
        Some(ParseError::UnresolvedSubcircuitParameter(Box::new(
            UnresolvedSubcircuitParameterError {
                subcircuit_name: self.subckt.name.clone(),
                canonical_subcircuit_name: self.subckt.name.to_ascii_uppercase(),
                instance_name: name.to_owned(),
                canonical_instance_name: name.to_ascii_uppercase(),
                qualified_instance_name: path.to_owned(),
                parameter_name: definition.name.to_owned(),
                canonical_parameter_name: definition.name.to_ascii_uppercase(),
                expression: definition.expression.to_owned(),
                missing_dependency,
                reason,
            },
        )))
    }
}
