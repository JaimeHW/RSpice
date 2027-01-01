//! What a test's variables are worth where its settings read them.
//!
//! A part's value, a source's field and an analysis's field may all be
//! expressions of the test's variables and of what `.param` notes on its
//! drawing define. The deck carries the parts' expressions to the engine; an
//! analysis's settings and a preview need the numbers before there is a deck.
//! [`TestValues`] gives them as the run reads them: each variable resolved by
//! the engine's own evaluator, each note by the engine's reading of the
//! deck's parameters.

use rspice_core::netlist::ParamContext;
use rspice_core::netlist::expr::{evaluate, parse_expression};
use rspice_design::schematic::document::SchematicDocument;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::design_variable_resolution::{
    is_known_to_the_engine, parameters_named_in,
};
use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;
use rspice_simulation_contract::field_expressions::{
    Unreadable, reads_expressions, work_out, worked_out_text,
};
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_vocabulary::product::AnalysisInstanceId;

/// How a refusal says the active test does not define a variable.
const NOT_DEFINED: &str = " is not defined in the active test.";
/// How a refusal says the active test defines a variable it cannot value.
const NO_VALUE: &str = " has no value in the active test: ";

/// A test's variables, each with its number or why it has none.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TestValues {
    /// Each variable with a value, as it is spelled, with that value.
    values: Vec<(String, f64)>,
    /// Each variable the test sets that has no value, with why.
    unresolved: Vec<(String, String)>,
}

/// A plan whose analyses' fields hold numbers, worked out at one point.
#[derive(Debug, Clone)]
pub struct WorkedOutPlan {
    pub plan: SimulationPlan,
    /// The fields whose expression gives no number, by analysis; an analysis
    /// without one is left out.
    pub unreadable: Vec<(AnalysisInstanceId, Vec<Unreadable>)>,
}

impl WorkedOutPlan {
    /// The fields of `analysis` whose expression gives no number.
    #[must_use]
    pub fn unreadable_in(&self, analysis: AnalysisInstanceId) -> &[Unreadable] {
        self.unreadable
            .iter()
            .find(|(held, _)| *held == analysis)
            .map_or(&[], |(_, unreadable)| unreadable)
    }

    /// `errors`, each "the analysis: why it cannot run", with the reason an
    /// expression gives no number in place of the one that says its text is
    /// none.
    #[must_use]
    pub fn explained(&self, errors: Vec<String>) -> Vec<String> {
        let explained = |error: String| {
            let mut reasons = self
                .unreadable
                .iter()
                .filter_map(|(analysis, unreadable)| {
                    let name = self.plan.instance(*analysis)?.display_name();
                    let held = unreadable
                        .iter()
                        .find(|held| error.contains(held.text.trim()))?;
                    Some((name, held))
                })
                .collect::<Vec<_>>();
            // Several analyses may hold the same text.
            reasons.sort_by_key(|(name, _)| !error.contains(*name));
            match reasons.first() {
                Some((name, held)) => format!("{name}: {}: {}", held.field, held.reason),
                None => error,
            }
        };
        errors.into_iter().map(explained).collect()
    }
}

impl TestValues {
    /// `variables` resolved as a run of their test resolves them.
    #[must_use]
    pub fn of(variables: &EffectiveDesignVariables) -> Self {
        let resolved = variables.resolve();
        let mut values = Vec::new();
        let mut unresolved = Vec::new();
        for (variable, value) in variables.iter().zip(resolved.values()) {
            match value {
                Ok(value) => values.push((variable.name.clone(), *value)),
                Err(reason) => unresolved.push((variable.name.clone(), reason.to_string())),
            }
        }
        Self { values, unresolved }
    }

    /// These variables with the `.param` `cards` the run's deck carries
    /// beside them, from the directive notes on the design the test runs,
    /// each valued by the engine's own reading of the deck's parameters.
    ///
    /// A run refuses a name a note defines that the test defines too, so a
    /// name the test defines keeps the test's value here; a note's name the
    /// deck cannot value is a name with no value, and says why.
    #[must_use]
    pub fn with_cards(mut self, cards: &[String]) -> Self {
        let mut defined = Vec::<String>::new();
        for card in cards {
            for name in crate::netlist_gen::defined_parameters(card) {
                let held = self.values.iter().map(|(held, _)| held);
                let held = held.chain(self.unresolved.iter().map(|(held, _)| held));
                let known = held
                    .chain(&defined)
                    .any(|held| held.eq_ignore_ascii_case(&name));
                if !known {
                    defined.push(name);
                }
            }
        }
        if defined.is_empty() {
            return self;
        }
        let mut deck = String::from("* the parameters a run's deck states\n");
        for (name, value) in &self.values {
            deck.push_str(&format!(".param {name}={value:e}\n"));
        }
        for card in cards {
            deck.push_str(card);
            deck.push('\n');
        }
        deck.push_str(".end\n");
        match rspice_core::netlist::parse_netlist(&deck) {
            Ok(netlist) => {
                for name in defined {
                    match netlist.params.get(&name) {
                        Some(value) if value.is_finite() => self.values.push((name, value)),
                        _ => self
                            .unresolved
                            .push((name, "its .param does not give a number".to_owned())),
                    }
                }
            }
            Err(error) => {
                let reason = match error {
                    rspice_core::netlist::ParseError::Syntax { message, .. } => message,
                    other => other.to_string(),
                };
                for name in defined {
                    self.unresolved.push((name, reason.clone()));
                }
            }
        }
        self
    }

    /// The variable called `name`, as it is spelled, with its value; matched
    /// without regard to case, as the deck matches it.
    #[must_use]
    pub fn named(&self, name: &str) -> Option<(&str, f64)> {
        self.values
            .iter()
            .find(|(held, _)| held.eq_ignore_ascii_case(name))
            .map(|(held, value)| (held.as_str(), *value))
    }

    /// The parameter scope an expression is read in, without a temperature.
    #[must_use]
    pub fn context(&self) -> ParamContext {
        let mut context = ParamContext::new();
        for (name, value) in &self.values {
            context.set(name, *value);
        }
        context
    }

    /// The first of `names` the test leaves without a value, said in a
    /// sentence that names it. `None` when every one has a value.
    pub fn refusal(&self, names: impl IntoIterator<Item = String>) -> Option<String> {
        names.into_iter().find_map(|name| {
            if self.named(&name).is_some() {
                return None;
            }
            Some(
                match self
                    .unresolved
                    .iter()
                    .find(|(held, _)| held.eq_ignore_ascii_case(&name))
                {
                    Some((held, reason)) => format!("{held}{NO_VALUE}{reason}."),
                    None => format!("{name}{NOT_DEFINED}"),
                },
            )
        })
    }

    /// Whether `message` is a refusal [`Self::refusal`] gave, which is the
    /// test's to fix.
    #[must_use]
    pub fn is_refusal(message: &str) -> bool {
        message.ends_with(NOT_DEFINED) || message.contains(NO_VALUE)
    }

    /// Put numbers in place of the expressions in `draft`'s fields, at
    /// `celsius`. A field whose expression gives none keeps it and is
    /// returned with why.
    pub fn work_out(&self, draft: &mut AnalysisDraft, celsius: f64) -> Vec<Unreadable> {
        if !reads_expressions(draft) {
            return Vec::new();
        }
        let mut context = self.context();
        context.set_circuit_temperature(celsius);
        work_out(draft, &mut |expression| self.number(expression, &context))
    }

    /// `text`, what a field holds, with the number each expression in it
    /// gives at `celsius` in the expression's place.
    ///
    /// # Errors
    ///
    /// Why an expression in it gives no number.
    pub fn work_out_text(&self, text: &str, celsius: f64) -> Result<String, String> {
        let mut context = self.context();
        context.set_circuit_temperature(celsius);
        worked_out_text(text, &mut |expression| self.number(expression, &context))
    }

    /// `plan` with every analysis's fields worked out at `celsius`, or `None`
    /// where no field holds an expression and the plan is its own.
    #[must_use]
    pub fn work_out_plan(&self, plan: &SimulationPlan, celsius: f64) -> Option<WorkedOutPlan> {
        if !plan
            .instances()
            .iter()
            .any(|instance| reads_expressions(instance.draft()))
        {
            return None;
        }
        let mut unreadable = Vec::new();
        let plan = plan.with_settings(|analysis, draft| {
            let left = self.work_out(draft, celsius);
            if !left.is_empty() {
                unreadable.push((analysis, left));
            }
        });
        Some(WorkedOutPlan { plan, unreadable })
    }

    /// The number `expression` gives in `context`, which holds these values.
    fn number(&self, expression: &str, context: &ParamContext) -> Result<f64, String> {
        let names = parameters_named_in(expression)
            .into_iter()
            .filter(|name| !is_known_to_the_engine(name));
        if let Some(refusal) = self.refusal(names) {
            return Err(refusal);
        }
        parse_expression(expression)
            .map_err(|error| error.to_string())
            .and_then(|parsed| evaluate(&parsed, context).map_err(|error| error.to_string()))
            .map_err(|error| format!("{{{expression}}} gives no number: {error}"))
    }
}

/// The `.param` cards the directive notes of `document`, the drawing a test
/// runs, write into its deck, in the order the deck carries them. A block's
/// notes are written inside its own sub-circuit, so only the top cell's reach
/// the whole deck.
#[must_use]
pub fn parameter_cards(document: &SchematicDocument) -> Vec<String> {
    document
        .design_notes
        .iter()
        .filter(|note| {
            note.kind == rspice_design::schematic::design_note::DesignNoteKind::SpiceDirective
        })
        .flat_map(|note| crate::netlist_gen::directive_cards(&note.text))
        .filter(|(_, keyword, _)| matches!(keyword.as_str(), ".param" | ".params"))
        .map(|(_, _, card)| card)
        .collect()
}

#[cfg(test)]
mod tests;
