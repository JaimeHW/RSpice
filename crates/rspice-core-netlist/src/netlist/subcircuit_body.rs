//! The body of a subcircuit, with the `.if` blocks its instances decide.
//!
//! A block whose conditions read a value an instance can set keeps every
//! branch, each read once into its own cards with its own names, because one
//! instance may take what another leaves out. The flattener chooses as it
//! expands an instance. Everything else that looks into a definition means
//! what any instance could hold, and goes through [`SubcircuitBody`], which
//! hands out the cards of every branch and has no way to ask for the body
//! without them.

use super::expr::{FunctionDef, FunctionProbeOperands, ParamContext, StatisticalParamMode};
use super::local_names::{
    BranchPath, ConditionalNames, LocalNames, model_family, name_without_branches,
};
use super::{
    Element, InitialCondition, NetlistSourceLocation, NodeSet, ParseDiagnostic, ParseError,
    UnreadSourceReason, UnreadSourceRegion,
};
use crate::Value;

/// The interpretation needed when a deferred expression is read during
/// hierarchy expansion. No parameter values or random state are captured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ExpressionReading {
    expressions: crate::config::ExpressionDialect,
    numbers: crate::spice_number::NumberReading,
    ltspice_operators: bool,
    qspice_operators: bool,
    signed_pwl_times: bool,
    exp_train_dialect: super::ExpTrainDialect,
    pub(crate) source_rules: super::SourceRules,
    source_profile: Option<super::SourceSimulator>,
    probes: FunctionProbeOperands,
    statistics: StatisticalParamMode,
}

impl ExpressionReading {
    pub(crate) fn capture(params: &ParamContext) -> Self {
        Self {
            expressions: params.expression_dialect(),
            numbers: crate::spice_number::number_reading(),
            ltspice_operators: params.ltspice_operators(),
            qspice_operators: params.qspice_operators,
            signed_pwl_times: params.signed_pwl_times(),
            exp_train_dialect: params.exp_train_dialect(),
            source_rules: params.source_rules,
            source_profile: params.source_profile,
            probes: params.function_probe_operands(),
            statistics: params.statistical_mode(),
        }
    }

    pub(crate) fn bind_behavioral(self, kind: &mut super::ElementKind, params: &ParamContext) {
        if let super::ElementKind::BehavioralVoltage { expression, .. }
        | super::ElementKind::BehavioralCurrent { expression, .. } = kind
            && (self.expressions != params.expression_dialect()
                || self.ltspice_operators != params.ltspice_operators()
                || self.qspice_operators != params.qspice_operators)
        {
            params.capture_source_expression(
                expression,
                self.qspice_operators != params.qspice_operators,
            );
        }
    }

    pub(crate) fn install(self, params: &mut ParamContext) {
        params.set_expression_dialect(self.expressions);
        params.set_ltspice_operators(self.ltspice_operators);
        params.qspice_operators = self.qspice_operators;
        params.set_signed_pwl_times(self.signed_pwl_times);
        params.set_exp_train_dialect(self.exp_train_dialect);
        params.source_rules = self.source_rules;
        params.source_profile = self.source_profile;
        params.set_function_probe_operands(self.probes);
        params.set_statistical_mode(self.statistics);
    }

    pub(crate) fn number_scope(self) -> Option<crate::spice_number::NumberReadingScope> {
        (self.numbers != crate::spice_number::number_reading())
            .then(|| crate::spice_number::read_numbers_as(self.numbers))
    }
}

/// Only deferred cards whose reading differs from their enclosing body need an
/// entry. Ordinary decks neither allocate the map nor form keys at expansion.
#[derive(Debug, Default, Clone)]
pub(crate) struct DeferredReadings(
    Option<std::sync::Arc<rustc_hash::FxHashMap<String, ExpressionReading>>>,
);

impl DeferredReadings {
    pub(crate) fn record(
        &mut self,
        key: &str,
        element: &Element,
        scope: &ParamContext,
        enclosing: ExpressionReading,
    ) {
        if matches!(
            element.kind,
            super::ElementKind::Subcircuit { .. }
                | super::ElementKind::VoltageSourceDeferred(_)
                | super::ElementKind::CurrentSourceDeferred(_)
        ) {
            let actual = ExpressionReading::capture(scope);
            if actual != enclosing {
                std::sync::Arc::make_mut(self.0.get_or_insert_with(Default::default))
                    .insert(key.to_owned(), actual);
            }
        }
    }

    pub(crate) fn enter(
        &self,
        holder: Option<&str>,
        name: &str,
        parent: &ParamContext,
    ) -> Option<(
        Box<ParamContext>,
        Option<crate::spice_number::NumberReadingScope>,
    )> {
        let reading = self
            .0
            .as_ref()?
            .get(&super::element_origin_key(holder, name))?;
        let mut params = Box::new(parent.clone());
        reading.install(&mut params);
        Some((params, reading.number_scope()))
    }
}

/// The cards of one stretch of a body: the whole of it, one branch of an
/// `.if` block, or what stands between two blocks.
#[derive(Debug, Clone, Default)]
pub struct BodyCards {
    pub elements: Vec<Element>,
    /// `.IC` hints.
    pub initial_conditions: Vec<InitialCondition>,
    pub node_sets: Vec<NodeSet>,
    /// `.PARAM` definitions with a value of their own.
    pub params: Vec<(String, Value)>,
    /// `.PARAM` definitions an instance evaluates.
    pub expr_params: Vec<(String, String)>,
    pub string_params: Vec<(String, String)>,
    /// `.FUNC` definitions.
    pub functions: Vec<FunctionDef>,
    /// What the models and subcircuits written here are filed as. Kept only
    /// in a body that has a block.
    pub(crate) declared: LocalNames,
}

impl BodyCards {
    /// Whether a card here defines a parameter or a function, which decides
    /// what the cards and conditions after it read.
    pub(crate) fn defines_values(&self) -> bool {
        !(self.params.is_empty()
            && self.expr_params.is_empty()
            && self.string_params.is_empty()
            && self.functions.is_empty())
    }

    /// Every `.PARAM` name defined here.
    pub fn parameter_names(&self) -> impl Iterator<Item = &str> {
        let texts = self.expr_params.iter().chain(&self.string_params);
        self.params
            .iter()
            .map(|(name, _)| name.as_str())
            .chain(texts.map(|(name, _)| name.as_str()))
    }
}

/// One `.if` ... `.endif` block that each instance decides.
#[derive(Debug, Clone)]
pub(crate) struct ConditionalBlock {
    /// In the order written; the first whose condition holds is taken.
    pub(crate) branches: Vec<BodyBranch>,
}

/// One branch of a [`ConditionalBlock`].
#[derive(Debug, Clone)]
pub(crate) struct BodyBranch {
    /// The condition as the deck writes it; `None` for `.else`.
    pub(crate) condition: Option<String>,
    /// The `.if`, `.elseif` or `.else` that opens it.
    pub(crate) opened_at: NetlistSourceLocation,
    /// The directive that closes it.
    pub(crate) closed_at: NetlistSourceLocation,
    /// What its elements' origins and its names are filed under, as the
    /// definition's own are filed under the definition's name.
    pub(crate) scope: String,
    pub(crate) body: SubcircuitBody,
    /// The first card here that could not be read, left out of `body`.
    pub(crate) unread: Option<UnreadCard>,
    /// What the parser warned of here, which counts once an instance takes
    /// the branch.
    pub(crate) warnings: Vec<ParseDiagnostic>,
}

impl BodyBranch {
    /// The lines of this branch of the subcircuit filed as `subcircuit`,
    /// when it has any, in one file, as they are when no instance takes it.
    pub(crate) fn lines(&self, subcircuit: &str) -> Option<UnreadSourceRegion> {
        let subcircuit = name_without_branches(subcircuit).into_owned();
        let reason = UnreadSourceReason::NoInstanceBranch { subcircuit };
        UnreadSourceRegion::between(&self.opened_at, &self.closed_at, reason)
    }

    /// Whether what is filed under `scope` is written in this branch.
    pub(crate) fn holds(&self, scope: &str) -> bool {
        filed_in(&self.scope, scope)
    }
}

/// Whether what is filed under `scope` is written in the branch filed under
/// `branch`, itself or in a subcircuit there.
pub(crate) fn filed_in(branch: &str, scope: &str) -> bool {
    scope
        .strip_prefix(branch)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', ':']))
}

/// `scope`, then every scope it is filed under, from the innermost out.
pub(crate) fn around(scope: &str) -> impl Iterator<Item = &str> {
    let outer = scope
        .rmatch_indices(['.', ':'])
        .map(|(end, _)| &scope[..end]);
    std::iter::once(scope).chain(outer)
}

/// A card of a branch that could not be read. The branch is refused to an
/// instance that takes it, and the card is nothing to the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnreadCard {
    pub(crate) origin: NetlistSourceLocation,
    /// Whether the refusal names the file, as it does for an included one.
    names_file: bool,
    message: String,
}

impl UnreadCard {
    /// The card at `origin`, line `line` of the text read, which `error`
    /// refuses.
    pub(crate) fn new(
        error: ParseError,
        origin: &NetlistSourceLocation,
        line: usize,
        included: bool,
    ) -> Self {
        let mut message = match error {
            ParseError::Syntax { message, .. } | ParseError::InvalidValue(message) => message,
            other => other.to_string(),
        };
        let mut names_file = included && origin.path.is_some();
        // What already says where the card is says it before the instance.
        for (place, is_file) in [
            (format!("{origin}: "), origin.path.is_some()),
            (format!("line {}: ", origin.line), false),
            (format!("line {line}: "), false),
        ] {
            if let Some(rest) = message.strip_prefix(&place) {
                message = rest.to_owned();
                names_file |= is_file;
            }
        }
        Self {
            origin: origin.clone(),
            names_file,
            message,
        }
    }

    /// The refusal of the branch to `instance`, which takes it.
    pub(crate) fn refused_to(&self, instance: &str) -> ParseError {
        let mut message = format!("in subcircuit instance '{instance}', {}", self.message);
        if self.names_file {
            message = format!("{}: {message}", self.origin);
        }
        ParseError::Syntax {
            line: self.origin.line,
            message,
        }
    }
}

/// What a body holds, for telling whether two readings of a deck are of the
/// same circuit: every card and condition, and not where they are written.
struct BodyIdentity<'a>(&'a SubcircuitBody);

struct CardsIdentity<'a>(&'a BodyCards);

struct BranchIdentity<'a>(&'a BodyBranch);

impl std::fmt::Debug for BodyIdentity<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let SubcircuitBody {
            first,
            rest,
            conditional_names,
            reading,
        } = self.0;
        let mut body = f.debug_struct("SubcircuitBody");
        body.field("first", &CardsIdentity(first));
        if let Some(reading) = reading
            && *reading != ExpressionReading::default()
        {
            body.field("reading", reading);
        }
        if !rest.is_empty() {
            let blocks = rest.iter().map(|(block, after)| {
                let branches = block.branches.iter().map(BranchIdentity);
                (branches.collect::<Vec<_>>(), CardsIdentity(after))
            });
            let stretches = std::iter::once(first).chain(rest.iter().map(|(_, after)| after));
            body.field("rest", &blocks.collect::<Vec<_>>());
            // What a name in the cards means follows from these.
            let declared = stretches.map(|cards| &cards.declared);
            body.field("declared", &declared.collect::<Vec<_>>());
            body.field("conditional_names", conditional_names);
        }
        body.finish()
    }
}

impl std::fmt::Debug for CardsIdentity<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let BodyCards {
            elements,
            initial_conditions,
            node_sets,
            params,
            expr_params,
            string_params,
            functions,
            declared: _,
        } = self.0;
        f.debug_struct("BodyCards")
            .field("elements", elements)
            .field("initial_conditions", initial_conditions)
            .field("node_sets", node_sets)
            .field("params", params)
            .field("expr_params", expr_params)
            .field("string_params", string_params)
            .field("functions", functions)
            .finish()
    }
}

impl std::fmt::Debug for BranchIdentity<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // No instance of a circuit takes a branch with an unread card.
        let BodyBranch {
            condition,
            opened_at: _,
            closed_at: _,
            scope,
            body,
            unread: _,
            warnings: _,
        } = self.0;
        f.debug_struct("BodyBranch")
            .field("condition", condition)
            .field("scope", scope)
            .field("body", &BodyIdentity(body))
            .finish()
    }
}

/// The body of a subcircuit definition.
#[derive(Debug, Clone, Default)]
pub struct SubcircuitBody {
    /// The declaration, defaults and cards share the definition's reading.
    pub(crate) reading: Option<ExpressionReading>,
    first: BodyCards,
    /// Each block, and the cards between it and the next.
    rest: Vec<(ConditionalBlock, BodyCards)>,
    pub(crate) conditional_names: Option<Box<ConditionalNames>>,
}

impl From<BodyCards> for SubcircuitBody {
    fn from(cards: BodyCards) -> Self {
        Self {
            first: cards,
            ..Self::default()
        }
    }
}

impl SubcircuitBody {
    /// The cards of every branch, in the order written.
    pub fn cards(&self) -> impl Iterator<Item = &BodyCards> {
        self.scoped_cards("").into_iter().map(|(_, cards)| cards)
    }

    pub fn cards_mut(&mut self) -> impl Iterator<Item = &mut BodyCards> {
        self.scoped_cards_mut("")
            .into_iter()
            .map(|(_, cards)| cards)
    }

    /// A text that is the same for two bodies exactly when their cards and
    /// conditions are, wherever the deck that holds them is.
    pub fn identity(&self) -> impl std::fmt::Debug + '_ {
        BodyIdentity(self)
    }

    /// The cards of a body that no `.if` block divides between instances.
    pub fn undivided(&self) -> Option<&BodyCards> {
        self.rest.is_empty().then_some(&self.first)
    }

    /// The elements of every branch, in the order written.
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.cards().flat_map(|cards| &cards.elements)
    }

    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut Element> {
        self.cards_mut().flat_map(|cards| &mut cards.elements)
    }

    /// The cards of every branch, each with the name their elements' origins
    /// are filed under: `scope` outside every block.
    pub(crate) fn scoped_cards<'a>(&'a self, scope: &'a str) -> Vec<(&'a str, &'a BodyCards)> {
        let mut found = Vec::with_capacity(1 + self.rest.len());
        self.gather(scope, &mut found);
        found
    }

    fn gather<'a>(&'a self, scope: &'a str, found: &mut Vec<(&'a str, &'a BodyCards)>) {
        found.push((scope, &self.first));
        for (block, after) in &self.rest {
            for branch in &block.branches {
                branch.body.gather(&branch.scope, found);
            }
            found.push((scope, after));
        }
    }

    pub(crate) fn scoped_cards_mut<'a>(
        &'a mut self,
        scope: &'a str,
    ) -> Vec<(&'a str, &'a mut BodyCards)> {
        let mut found = Vec::with_capacity(1 + self.rest.len());
        self.gather_mut(scope, &mut found);
        found
    }

    fn gather_mut<'a>(&'a mut self, scope: &'a str, found: &mut Vec<(&'a str, &'a mut BodyCards)>) {
        found.push((scope, &mut self.first));
        for (block, after) in &mut self.rest {
            for branch in &mut block.branches {
                branch.body.gather_mut(&branch.scope, found);
            }
            found.push((scope, after));
        }
    }

    /// The cards whose elements' origins are filed under `filed_under`, when
    /// this body, whose own are filed under `scope`, has any.
    pub(crate) fn cards_filed_under_mut<'a>(
        &'a mut self,
        scope: &'a str,
        filed_under: &str,
    ) -> Option<&'a mut BodyCards> {
        // A branch is filed under a name that starts with that of the body
        // around it.
        let start = filed_under.get(..scope.len());
        if !start.is_some_and(|start| start.eq_ignore_ascii_case(scope)) {
            return None;
        }
        if filed_under.len() == scope.len() {
            return Some(&mut self.first);
        }
        let blocks = self.rest.iter_mut().map(|(block, _)| block);
        blocks
            .flat_map(|block| &mut block.branches)
            .find_map(|branch| {
                let scope = &branch.scope;
                branch.body.cards_filed_under_mut(scope, filed_under)
            })
    }

    /// Whether an instance decides anything of this body.
    pub(crate) fn has_blocks(&self) -> bool {
        !self.rest.is_empty()
    }

    /// The cards before the first block, then each block with the cards
    /// after it, for the flattener to choose from.
    pub(crate) fn stretches(&self) -> (&BodyCards, &[(ConditionalBlock, BodyCards)]) {
        (&self.first, &self.rest)
    }

    /// Every block, those inside a branch of another included.
    pub(crate) fn blocks(&self) -> Vec<&ConditionalBlock> {
        let mut found = Vec::new();
        for (block, _) in &self.rest {
            found.push(block);
            for branch in &block.branches {
                found.extend(branch.body.blocks());
            }
        }
        found
    }

    /// The branches of every block, those inside another branch included.
    pub(crate) fn branches(&self) -> Vec<&BodyBranch> {
        let mut found = Vec::new();
        for branch in self.rest.iter().flat_map(|(block, _)| &block.branches) {
            found.push(branch);
            found.extend(branch.body.branches());
        }
        found
    }

    /// Keep `card` for the instances that take the branch filed under
    /// `scope`, when this body has it and it keeps none yet.
    pub(crate) fn keep_unread(&mut self, scope: &str, card: &UnreadCard) {
        for (block, _) in &mut self.rest {
            for branch in &mut block.branches {
                if branch.scope == scope {
                    branch.unread.get_or_insert_with(|| card.clone());
                }
                branch.body.keep_unread(scope, card);
            }
        }
    }

    /// The cards of every branch, each with where it stands.
    pub(crate) fn placed_cards_mut(&mut self) -> Vec<(BranchPath, &mut BodyCards)> {
        let mut found = Vec::new();
        self.place(&BranchPath::new(), &mut 0, &mut found);
        found
    }

    fn place<'a>(
        &'a mut self,
        at: &BranchPath,
        blocks: &mut usize,
        found: &mut Vec<(BranchPath, &'a mut BodyCards)>,
    ) {
        found.push((at.clone(), &mut self.first));
        for (block, after) in &mut self.rest {
            let number = *blocks;
            *blocks += 1;
            for (index, branch) in block.branches.iter_mut().enumerate() {
                let mut inside = at.clone();
                inside.push((number, index));
                branch.body.place(&inside, blocks, found);
            }
            found.push((at.clone(), after));
        }
    }

    /// What the cards of every branch declare, each with where it stands: in
    /// the branch `at`, the next block being number `blocks`.
    pub(crate) fn place_names<'a>(
        &'a self,
        at: &BranchPath,
        blocks: &mut usize,
        found: &mut Vec<(BranchPath, &'a LocalNames)>,
    ) {
        found.push((at.clone(), &self.first.declared));
        for (block, after) in &self.rest {
            let number = *blocks;
            *blocks += 1;
            for (index, branch) in block.branches.iter().enumerate() {
                let mut inside = at.clone();
                inside.push((number, index));
                branch.body.place_names(&inside, blocks, found);
            }
            found.push((at.clone(), &after.declared));
        }
    }

    /// Add the model card `name` of `model_type`, written in `scope`, to the
    /// names declared here, and return what it is filed as. LTspice picks
    /// among one scope's cards of one name by the device that names them, so
    /// a card of another family than the first takes a name of its own.
    pub(crate) fn declare_model(&mut self, scope: &str, name: &str, model_type: &str) -> String {
        let family = model_family(model_type);
        let mut filed_as = format!("{scope}::{name}");
        let first = std::iter::once(&self.first)
            .chain(self.rest.iter().map(|(_, after)| after))
            .find_map(|cards| cards.declared.first_model_family(name));
        if let (Some(Some(first)), Some(family)) = (first, family)
            && first != family
        {
            filed_as = format!("{filed_as}@{family}");
        }
        self.open()
            .declared
            .declare_model(name, model_type, filed_as.clone());
        filed_as
    }

    /// The cards the parser is adding to.
    pub(crate) fn open(&mut self) -> &mut BodyCards {
        self.rest
            .last_mut()
            .map_or(&mut self.first, |(_, after)| after)
    }

    /// Close `block`; the cards that follow it start a stretch of their own.
    pub(crate) fn push_block(&mut self, block: ConditionalBlock) {
        self.rest.push((block, BodyCards::default()));
    }
}

#[cfg(test)]
mod tests {
    use super::super::Netlist;

    /// A saved run names the circuit it is of by this text, so that of a body
    /// without `.if` blocks stays what it was when no body had any.
    #[test]
    fn a_body_without_blocks_is_identified_by_its_cards_alone() {
        let deck = "\
one body
X1 a 0 cell
.subckt cell p n
.param K=2
.param T={K*2}
.ends
.end
";
        let netlist = Netlist::parse(deck).expect("the deck parses");
        let body = &netlist.subcircuits[0].body;
        assert_eq!(
            format!("{:?}", body.identity()),
            "SubcircuitBody { first: BodyCards { elements: [], initial_conditions: [], \
             node_sets: [], params: [(\"K\", 2.0)], expr_params: [(\"T\", \"K*2\")], \
             string_params: [], functions: [] } }"
        );
    }
}
