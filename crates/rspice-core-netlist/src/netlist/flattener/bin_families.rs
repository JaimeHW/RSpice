//! The geometry-bin families subcircuits hold, and which of a family's cards
//! one transistor can run as.
//!
//! A process kit writes a transistor as a subcircuit holding a family of a
//! hundred or so cards, each for a range of lengths and widths, whose values
//! read the subcircuit's parameters. Every transistor so has cards of its
//! own, and the engine runs it as the one its size falls in. Reading all of
//! them for each transistor was most of the time a deck took to flatten and
//! 3.5 MB a transistor, so a card it cannot run as is left out.
//!
//! The engine still chooses. A card is left out only when its bounds are
//! plain numbers that hold neither the size the transistor gives nor that
//! size under `.OPTIONS SCALE`, by the test the engine itself applies
//! ([`ModelBinCardGeometry::contains`]). Anything short of that certainty
//! keeps every card.
//!
//! The deck's random stream moves past what a left-out card would draw all the
//! same: the draws of a deck come from one stream, and taking fewer of them
//! would change every value drawn after.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use super::super::expr::{
    Expr, MODEL_TEMPERATURE_PARAMETERS, ParamContext, StatisticalParamMode, draws_random_sample,
    fixed_stream_steps,
};
use super::super::model_bin::{BIN_SIZE_PARAMETERS, ModelBinAxisRange, ModelBinCardGeometry};
use super::super::{ElementKind, ModelDef, SubcircuitDef};
use super::bin_suffix;
use crate::Value;
use rspice_core_base::statistical_draws;

/// The cards a family name reaches, `<family>.<bin>` each.
pub(super) struct BinFamily {
    /// Where they are in the deck's models, in the order declared.
    pub(super) cards: Vec<usize>,
    /// Whether any of them reads the scope it is used in, so that each
    /// instance has cards of its own.
    pub(super) scoped: bool,
    /// What choosing among them takes; `None` when every instance keeps
    /// every card.
    pub(super) choice: Option<BinChoice>,
}

/// How the cards an instance cannot run as are told from those it can.
pub(super) struct BinChoice {
    /// The family's cards, as [`BinFamily::cards`] orders them.
    cards: Vec<BinCard>,
    reads: ExpressionReads,
    /// Whether an instance has read every card whole. The first one does, so
    /// a card that cannot be read refuses the deck whichever card runs.
    pub(super) read_whole: Cell<bool>,
}

struct BinCard {
    geometry: ModelBinCardGeometry,
    /// The card with only what draws at random in it, when anything does.
    drawing: Option<ModelDef>,
    /// How far reading it moves the deck's random stream, when that is the
    /// same in every scope.
    stream_steps: Option<u64>,
}

/// A transistor's length, width and fin count, each where it gives one.
#[derive(Clone, Copy)]
pub(super) struct BinSize([Option<Value>; 3]);

impl BinSize {
    pub(super) fn of(params: &[(String, Value)]) -> Self {
        Self(BIN_SIZE_PARAMETERS.map(|names| {
            params
                .iter()
                .find(|(name, _)| names.iter().any(|own| own.eq_ignore_ascii_case(name)))
                .map(|(_, value)| *value)
        }))
    }

    pub(super) fn is_given_by(name: &str) -> bool {
        BIN_SIZE_PARAMETERS
            .iter()
            .any(|names| names.iter().any(|own| own.eq_ignore_ascii_case(name)))
    }
}

/// The parameters and functions some expressions read, in upper case.
#[derive(Default)]
pub(super) struct ExpressionReads {
    pub(super) parameters: HashSet<String>,
    pub(super) functions: HashSet<String>,
}

/// What an expression draws at random.
pub(super) struct ExpressionDraws {
    pub(super) any: bool,
    /// As [`fixed_stream_steps`] has it.
    stream_steps: Option<u64>,
}

impl ExpressionReads {
    /// Add what `text` reads, and say what it draws at random. `None` for an
    /// expression whose reading its text does not settle: one that does not
    /// parse, or that reads the temperature, which the engine sets.
    pub(super) fn add(&mut self, text: &str) -> Option<ExpressionDraws> {
        if super::super::parse_deferred_xspice_complex(text).is_some()
            || super::super::parse_deferred_xspice_complex_vector(text).is_some()
        {
            return None;
        }
        let parsed = super::super::expr::parse_expression(text).ok()?;
        let mut draws = false;
        let mut pending = vec![&parsed];
        while let Some(node) = pending.pop() {
            match node {
                Expr::Number(_) | Expr::ComplexNumber(_) | Expr::StringLiteral(_) => {}
                Expr::Param(name) => {
                    let name = name.to_ascii_uppercase();
                    if MODEL_TEMPERATURE_PARAMETERS.contains(&name.as_str()) {
                        return None;
                    }
                    self.parameters.insert(name);
                }
                Expr::UnaryOp { operand, .. } => pending.push(operand),
                Expr::BinOp { left, right, .. } => pending.extend([&**left, &**right]),
                Expr::FnCall { name, args } => {
                    let name = name.to_ascii_uppercase();
                    draws |= draws_random_sample(&name, args.len());
                    self.functions.insert(name);
                    pending.extend(args);
                }
            }
        }
        Some(ExpressionDraws {
            any: draws,
            stream_steps: fixed_stream_steps(&parsed),
        })
    }
}

impl BinFamily {
    /// The family `name` reaches among `models`. `sole` says one element in
    /// all the deck's subcircuits names it, so each scope it is read in has
    /// one size to keep cards for.
    pub(super) fn of(models: &[ModelDef], name: &str, sole: bool) -> Self {
        let cards: Vec<usize> = models
            .iter()
            .enumerate()
            .filter(|(_, card)| bin_suffix(&card.name, name).is_some())
            .map(|(index, _)| index)
            .collect();
        let own = || cards.iter().map(|&index| &models[index]);
        let scoped = own()
            .any(|card| !card.expr_params.is_empty() || !card.real_vector_expr_params.is_empty());
        let choice = (scoped && sole).then(|| BinChoice::of(own())).flatten();
        Self {
            cards,
            scoped,
            choice,
        }
    }
}

impl BinChoice {
    /// `None` unless every card's bounds are plain numbers the engine takes,
    /// every expression's reading is settled by its text, and the cards are
    /// of one type and LEVEL, which the engine reads off whichever of them
    /// comes first.
    fn of<'m>(models: impl Iterator<Item = &'m ModelDef> + Clone) -> Option<Self> {
        let first = models.clone().next()?;
        let level = plain_parameter(first, "LEVEL").ok()?;
        let mut reads = ExpressionReads::default();
        let cards = models
            .map(|card| {
                let alike = card.model_type.eq_ignore_ascii_case(&first.model_type)
                    && plain_parameter(card, "LEVEL") == Ok(level);
                let geometry =
                    ModelBinCardGeometry::read(|name| plain_parameter(card, name)).ok()?;
                let reversed = [geometry.length, geometry.width, geometry.nfin]
                    .into_iter()
                    .any(ModelBinAxisRange::is_reversed);
                if !alike || !geometry.is_bounded() || reversed {
                    return None;
                }
                let mut drawing = ModelDef {
                    name: card.name.clone(),
                    model_type: card.model_type.clone(),
                    params: Vec::new(),
                    expr_params: Vec::new(),
                    string_params: Vec::new(),
                    string_vector_params: Vec::new(),
                    real_vector_params: Vec::new(),
                    real_vector_expr_params: Vec::new(),
                    integer_vector_params: Vec::new(),
                    tolerances: Vec::new(),
                };
                let mut stream_steps = Some(0);
                for (name, expression) in &card.expr_params {
                    let draws = reads.add(expression)?;
                    stream_steps = stream_steps.zip(draws.stream_steps).map(|(a, b)| a + b);
                    if draws.any {
                        drawing.expr_params.push((name.clone(), expression.clone()));
                    }
                }
                for (name, entries) in &card.real_vector_expr_params {
                    let mut any = false;
                    for expression in entries {
                        let draws = reads.add(expression)?;
                        stream_steps = stream_steps.zip(draws.stream_steps).map(|(a, b)| a + b);
                        any |= draws.any;
                    }
                    if any {
                        drawing
                            .real_vector_expr_params
                            .push((name.clone(), entries.clone()));
                    }
                }
                let draws =
                    !drawing.expr_params.is_empty() || !drawing.real_vector_expr_params.is_empty();
                Some(BinCard {
                    geometry,
                    drawing: draws.then_some(drawing),
                    stream_steps,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            cards,
            reads,
            read_whole: Cell::new(false),
        })
    }

    /// What the cards' expressions read.
    pub(super) fn reads(&self) -> &ExpressionReads {
        &self.reads
    }

    /// Take from the deck's random stream what reading the card at `position`
    /// in `scope` would: past it at once, or, when how far that is depends on
    /// the scope or a Monte Carlo trial is recording what it draws, by
    /// reading the part of the card given back, which draws it.
    pub(super) fn draw_unread(&self, position: usize, scope: &ParamContext) -> Option<&ModelDef> {
        let card = &self.cards[position];
        if let Some(steps) = card.stream_steps
            && scope.statistical_mode() == StatisticalParamMode::Sample
            && !statistical_draws::is_recording()
        {
            scope.random().skip(steps);
            return None;
        }
        card.drawing.as_ref()
    }

    /// Which cards a transistor of `size` can run as under `.OPTIONS SCALE`
    /// `scale`: those whose bounds hold its length and width, each as given
    /// or scaled. Which the engine compares is for the card's LEVEL and the
    /// parameter's spelling to say, so all of them count. `None` when no card
    /// holds the size scaled as the option asks: the engine may refuse it,
    /// and names the nearest card of the whole family when it does.
    pub(super) fn landing(&self, size: BinSize, scale: Option<Value>) -> Option<Vec<bool>> {
        let BinSize([length, width, fins]) = size;
        let holds = |card: &BinCard, along: Value, across: Value| {
            card.geometry.contains(
                length.map(|length| length * along),
                width.map(|width| width * across),
                fins,
            )
        };
        let scale = scale.unwrap_or(1.0);
        if !self.cards.iter().any(|card| holds(card, scale, scale)) {
            return None;
        }
        Some(
            self.cards
                .iter()
                .map(|card| {
                    holds(card, scale, scale)
                        || holds(card, 1.0, 1.0)
                        || holds(card, scale, 1.0)
                        || holds(card, 1.0, scale)
                })
                .collect(),
        )
    }
}

/// The plain number `card` gives `name`, or none when it gives nothing:
/// refused when it gives it any other way.
fn plain_parameter(card: &ModelDef, name: &str) -> Result<Option<Value>, ()> {
    let named = |candidate: &str| candidate.eq_ignore_ascii_case(name);
    if card.expr_params.iter().any(|(own, _)| named(own))
        || card.string_params.iter().any(|(own, _)| named(own))
        || card.string_vector_params.iter().any(|(own, _)| named(own))
        || card.real_vector_params.iter().any(|(own, _)| named(own))
        || card.integer_vector_params.iter().any(|(own, _)| named(own))
        || card
            .real_vector_expr_params
            .iter()
            .any(|(own, _)| named(own))
    {
        return Err(());
    }
    match card.params.iter().find(|(own, _)| named(own)) {
        Some((_, value)) if value.is_finite() => Ok(Some(*value)),
        Some(_) => Err(()),
        None => Ok(None),
    }
}

/// How many elements in `subcircuits` name each name a subcircuit has of its
/// own as a transistor's model, or as what an instance is of, by the name in
/// upper case.
pub(super) fn elements_by_family<'s>(
    subcircuits: impl Iterator<Item = &'s SubcircuitDef>,
) -> HashMap<String, usize> {
    let mut elements = HashMap::new();
    for element in subcircuits.flat_map(SubcircuitDef::elements) {
        let (ElementKind::Mosfet { model: name, .. }
        | ElementKind::Subcircuit {
            subckt_name: name, ..
        }) = &element.kind
        else {
            continue;
        };
        if name.contains("::") {
            *elements.entry(name.to_ascii_uppercase()).or_insert(0) += 1;
        }
    }
    elements
}

#[cfg(test)]
mod tests {
    use super::super::{FlattenedNetlist, FlattenerConfig};
    use crate::abort_signal::NoAbort;
    use crate::netlist::{Netlist, flatten_netlist_with_models_config_with_abort};

    /// A kit's transistor: four cards over two lengths and two widths in
    /// microns, whose values read the instance and draw its mismatch.
    const TRANSISTOR: &str = ".subckt nch d g s b params: w=1 l=0.5 mult=1\n\
         m1 d g s b nch__model w={w} l={l}\n\
         .model nch__model.0 nmos level=1 lmin=0.1u lmax=1u wmin=0.1u wmax=1u vto={0.4+agauss(0,0.01,1)/sqrt(w*l*mult)} kp=1e-4\n\
         .model nch__model.1 nmos level=1 lmin=0.1u lmax=1u wmin=1u wmax=10u vto={0.5+agauss(0,0.01,1)} kp={1e-4*l}\n\
         .model nch__model.2 nmos level=1 lmin=1u lmax=10u wmin=0.1u wmax=1u vto={0.6+w/100} kp=1e-4\n\
         .model nch__model.3 nmos level=1 lmin=1u lmax=10u wmin=1u wmax=10u vto={0.7+agauss(0,0.01,1)} kp=1e-4\n\
         .ends\n";

    fn flattened(deck: &str, every_bin_card: bool) -> FlattenedNetlist {
        let netlist = Netlist::parse(deck).expect("the deck parses");
        flatten_netlist_with_models_config_with_abort(
            &netlist,
            FlattenerConfig {
                every_bin_card,
                ..FlattenerConfig::default()
            },
            &NoAbort,
        )
        .expect("the deck flattens")
    }

    /// The bins each instance keeps, by its path: `X1 0` and on.
    fn kept(flattened: &FlattenedNetlist) -> Vec<String> {
        flattened
            .scoped_models
            .iter()
            .map(|card| {
                let (family, bin) = card.name.rsplit_once('.').expect("a bin's name");
                let (_, path) = family.rsplit_once("__").expect("a scoped name");
                format!("{} {bin}", path.to_ascii_uppercase())
            })
            .collect()
    }

    /// Flatten `deck` both ways and hold every card kept to the one it is
    /// when all are, the later draws included; the bins kept are returned.
    fn kept_as_when_all_are(deck: &str) -> Vec<String> {
        let some = flattened(deck, false);
        let all = flattened(deck, true);
        assert_eq!(
            format!("{:?}", some.elements),
            format!("{:?}", all.elements),
            "{deck}"
        );
        for card in &some.scoped_models {
            let whole = all
                .scoped_models
                .iter()
                .find(|whole| whole.name == card.name)
                .expect("a kept card is one of them all");
            assert_eq!(format!("{card:?}"), format!("{whole:?}"), "{deck}");
        }
        kept(&some)
    }

    #[test]
    fn a_transistor_keeps_the_bins_its_size_can_land_in() {
        let deck = |transistor: &str| {
            format!(
                "kit transistors\n{transistor}\
                 x1 1 2 0 0 nch w=0.5u l=0.5u\n\
                 x2 1 2 0 0 nch w=2u l=2u\n\
                 x3 1 2 0 0 nch w=2u l=1u\n\
                 x4 1 2 0 0 nch w=20u l=1u\n\
                 x5 1 2 0 0 nch w=0.5u l=0.5u mult=2\n.end\n"
            )
        };
        // How many numbers one card draws follows the size in the second.
        let sized = TRANSISTOR.replace("0.5+agauss(0,0.01,1)", "0.5+if(w>1u,agauss(0,0.01,1),0)");
        assert_ne!(sized, TRANSISTOR);
        for transistor in [TRANSISTOR, &sized] {
            // X3 sits on the edge two cards share; no card holds X4, which
            // the engine refuses naming the nearest of them all.
            assert_eq!(
                kept_as_when_all_are(&deck(transistor)),
                [
                    "X1 0", "X2 3", "X3 1", "X3 3", "X4 0", "X4 1", "X4 2", "X4 3", "X5 0"
                ]
            );
        }
        // Sizes in microns under the kit's scale: a card's LEVEL says whether
        // the engine scales them, so a card that holds either is kept.
        let drawn = format!(
            "kit transistors\n{TRANSISTOR}.options scale=1u\n\
             x1 1 2 0 0 nch w=0.5 l=0.5\n\
             x2 1 2 0 0 nch w=2 l=2\n.end\n"
        );
        assert_eq!(kept_as_when_all_are(&drawn), ["X1 0", "X2 3"]);
    }

    /// Where a card's text does not settle its bounds or what it draws, or
    /// one scope serves two sizes, the engine is given every card.
    #[test]
    fn a_transistor_keeps_every_bin_where_its_size_does_not_settle_one() {
        let every = ["X1 0", "X1 1", "X1 2", "X1 3"];
        for (written, instead) in [
            ("lmin=1u lmax=10u wmin=1u", "lmin=1u lmax=10u wmin={1u}"),
            ("vto={0.6+w/100}", "vto={0.6+temper/100}"),
            ("vto={0.6+w/100}", "vto={0.6+shift(w)}"),
            (
                "nmos level=1 lmin=1u lmax=10u wmin=0.1u",
                "nmos level=3 lmin=1u lmax=10u wmin=0.1u",
            ),
            (
                "m1 d g s b nch__model w={w} l={l}\n",
                "m1 d g s b nch__model w={w} l={l}\nm2 d g s b nch__model w={4*w} l={l}\n",
            ),
            ("w={w} l={l}", "w={w*agauss(1,0.01,1)} l={l}"),
        ] {
            let transistor = TRANSISTOR.replace(written, instead);
            assert_ne!(transistor, TRANSISTOR, "{written}");
            let deck = format!(
                "kit transistor\n.func shift(x) {{agauss(0,x,1)}}\n{transistor}\
                 x1 1 2 0 0 nch w=0.5u l=0.5u\n.end\n"
            );
            assert_eq!(kept_as_when_all_are(&deck), every, "{instead}");
        }
    }

    /// The card a kit's transistor runs is read back as the kit writes it,
    /// whatever instance it was kept for, and a card outside every
    /// subcircuit, and one of another instance, as they stand.
    #[test]
    fn a_card_kept_for_an_instance_is_read_back_as_its_file_writes_it() {
        let deck = format!(
            "kit transistor\n{TRANSISTOR}\
             .subckt pair a b\nx_m a b 0 0 nch w=0.5u l=0.5u\n.ends\n\
             x1 1 2 pair\n.end\n"
        );
        let flat = flattened(&deck, false);
        let [card] = flat.scoped_models.as_slice() else {
            panic!("the transistor keeps one card: {:?}", flat.scoped_models);
        };
        let written =
            |element: &str| crate::netlist::card_as_written(&card.name, element).to_lowercase();
        assert_eq!(written("X1.X_M.M1"), "nch__model.0", "{}", card.name);
        assert_eq!(written("X2.M1"), "nch__model__x1_x_m.0", "{}", card.name);
        assert_eq!(crate::netlist::card_as_written("nch.3", "X1.M1"), "nch.3");
        assert_eq!(crate::netlist::card_as_written("nmos_x1", "M1"), "nmos_x1");
    }

    /// `X1.M` and `X1_M` are two transistors, whose cards were once the first
    /// one's alone.
    #[test]
    fn paths_that_spell_one_name_keep_cards_of_their_own() {
        let deck = format!(
            "two paths\n{TRANSISTOR}\
             .subckt pair a b\nx_m a b 0 0 nch w=0.5u l=0.5u\n.ends\n\
             x1 1 2 pair\n\
             x1_x_m 1 2 0 0 nch w=2u l=2u\n.end\n"
        );
        assert_eq!(kept_as_when_all_are(&deck), ["X1_X_M 0", "X1_X_M_2 3"]);
    }
}
