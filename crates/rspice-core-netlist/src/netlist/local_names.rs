//! The models and subcircuits a subcircuit's body declares, and which of
//! them a card in the body names.
//!
//! Every name a body declares is the subcircuit's own, wherever in the body
//! it stands, and the first declaration of a name wins. Where an `.if` block
//! that each instance decides declares one, what the name means differs
//! between instances: a card then names `<scope>::<name>`, `<scope>` being
//! the [`ConditionalNames`] of the subcircuit, and the flattener looks the
//! name up again for the instance it expands.

use std::borrow::Cow;
use std::collections::BTreeMap;

use rustc_hash::FxHashMap;

use super::{Element, ElementKind, SubcircuitBody, SubcircuitDef};

/// How a card looks up a name it writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum LocalReference {
    /// An X line's subcircuit, or the model card of a module.
    Master,
    /// A device's model, of the family it runs when that is told apart.
    Model(Option<&'static str>),
}

/// The device families model cards serve, each named by its first type.
const MODEL_FAMILIES: &[&[&str]] = &[
    &["D"],
    &["NPN", "PNP", "LPNP"],
    &["NMOS", "PMOS", "VDMOS"],
    &["NJF", "PJF"],
    &["NMF", "PMF", "NHFET", "PHFET", "NIGBT", "PIGBT"],
    &["SW", "VSWITCH", "VSW"],
    &["CSW", "ISWITCH", "ISW"],
];

/// The family whose devices pick a card out of a family of geometry bins.
const BINNED_FAMILY: &str = "NMOS";

/// The family a model type serves, by the family's first type.
pub(crate) fn model_family(model_type: &str) -> Option<&'static str> {
    MODEL_FAMILIES
        .iter()
        .find(|family| {
            family
                .iter()
                .any(|kind| kind.eq_ignore_ascii_case(model_type))
        })
        .map(|family| family[0])
}

/// Whether a card's type names no native device, so that the card can only
/// stand for a module a source file declares and an `X` or `N` line may name it.
fn names_no_native_device(model_type: &str) -> bool {
    model_family(model_type).is_none()
        && !["R", "C"]
            .iter()
            .any(|kind| kind.eq_ignore_ascii_case(model_type))
}

/// The model family an element names its model from, when cards of several
/// families may share a name.
fn element_model_family(kind: &ElementKind) -> Option<&'static str> {
    match kind {
        ElementKind::Diode { .. } => Some("D"),
        ElementKind::Bjt { .. } => Some("NPN"),
        ElementKind::Mosfet { .. } => Some("NMOS"),
        ElementKind::Jfet { .. } => Some("NJF"),
        ElementKind::Mesfet { .. } => Some("NMF"),
        ElementKind::VSwitch { .. } => Some("SW"),
        ElementKind::ISwitch { .. } => Some("CSW"),
        _ => None,
    }
}

/// The models and subcircuits a stretch of a body declares, by their names in
/// upper case, each with the name the deck files its definition under.
#[derive(Debug, Clone, Default)]
pub(crate) struct LocalNames {
    models: BTreeMap<String, Vec<LocalModel>>,
    subcircuits: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct LocalModel {
    family: Option<&'static str>,
    names_module: bool,
    filed_as: String,
}

impl LocalNames {
    /// How many ways [`Self::find`] tries, the surest first.
    const WAYS: usize = 3;

    pub(crate) fn declare_model(&mut self, name: &str, model_type: &str, filed_as: String) {
        self.models
            .entry(name.to_ascii_uppercase())
            .or_default()
            .push(LocalModel {
                family: model_family(model_type),
                names_module: names_no_native_device(model_type),
                filed_as,
            });
    }

    /// The family of the first model card named `name`, when there is one.
    pub(crate) fn first_model_family(&self, name: &str) -> Option<Option<&'static str>> {
        let cards = self.models.get(&name.to_ascii_uppercase())?;
        cards.first().map(|card| card.family)
    }

    pub(crate) fn declare_subcircuit(&mut self, name: &str, filed_as: &str) {
        self.subcircuits
            .insert(name.to_ascii_uppercase(), filed_as.to_owned());
    }

    /// What `name`, in upper case, is here to a card that looks it up as
    /// `reference`, by the `way`th way.
    fn find(&self, reference: LocalReference, name: &str, way: usize) -> Option<&str> {
        let models = || self.models.get(name).into_iter().flatten();
        let found = match (reference, way) {
            (LocalReference::Master, 0) => return self.subcircuits.get(name).map(String::as_str),
            (LocalReference::Master, 1) => models().find(|model| model.names_module),
            (LocalReference::Model(Some(family)), 0) => {
                models().find(|model| model.family == Some(family))
            }
            (LocalReference::Model(_), 1) => models().next(),
            (LocalReference::Model(Some(BINNED_FAMILY)), 2) => return self.bin_family(name),
            _ => None,
        };
        found.map(|model| model.filed_as.as_str())
    }

    /// The scoped name of the bin family `name` names when its geometry bins
    /// are declared here, as SKY130's `sky130_fd_pr__nfet_01v8` does with
    /// `.model sky130_fd_pr__nfet_01v8__model.0 nmos` and on inside its body:
    /// a transistor naming the family picks among the cards `<name>.<bin>`,
    /// as ngspice's binning does.
    fn bin_family(&self, name: &str) -> Option<&str> {
        self.models.iter().find_map(|(declared, cards)| {
            let bin = declared.strip_prefix(name)?.strip_prefix('.')?;
            let filed_as = &cards.first()?.filed_as;
            let end = filed_as.len().checked_sub(bin.len() + 1)?;
            (!bin.is_empty()).then(|| filed_as.get(..end)).flatten()
        })
    }

    /// Every way a card can look up something declared here.
    fn references(&self) -> impl Iterator<Item = (LocalReference, String)> {
        let families = MODEL_FAMILIES.iter().map(|family| Some(family[0]));
        let ways = families
            .chain([None])
            .map(LocalReference::Model)
            .chain([LocalReference::Master])
            .collect::<Vec<_>>();
        let models = self.models.keys().flat_map(move |name| {
            let binned = name
                .match_indices('.')
                .map(|(at, _)| (LocalReference::Model(Some(BINNED_FAMILY)), &name[..at]));
            ways.clone()
                .into_iter()
                .map(|way| (way, name.as_str()))
                .chain(binned)
        });
        let subcircuits = self.subcircuits.keys();
        models
            .chain(subcircuits.map(|name| (LocalReference::Master, name.as_str())))
            .map(|(reference, name)| (reference, name.to_owned()))
    }
}

/// Where a stretch stands: each block it is inside, by number, and which of
/// the block's branches it is in.
pub(crate) type BranchPath = Vec<(usize, usize)>;

/// A subcircuit around a card, and what it declares.
pub(crate) struct Surrounding<'a> {
    /// The name its definition is filed under.
    pub(crate) subcircuit: &'a str,
    /// What each stretch of its body declares, and where the stretch stands.
    pub(crate) stretches: Vec<(BranchPath, &'a LocalNames)>,
    /// Where the card stands.
    pub(crate) place: BranchPath,
}

/// The name a card is to write for `name`, in upper case, which it looks up
/// as `reference` in the subcircuits `around` it, innermost first, from the
/// `level`th outward. `None` when none declares it.
pub(crate) fn resolve(
    around: &[Surrounding<'_>],
    level: usize,
    reference: LocalReference,
    name: &str,
) -> Option<String> {
    for way in 0..LocalNames::WAYS {
        for (index, subcircuit) in around.iter().enumerate().skip(level) {
            // A subcircuit is found in the one that defines it, and in no
            // definition around that one.
            if (reference, way) == (LocalReference::Master, 0) && index > 0 {
                break;
            }
            for (path, names) in &subcircuit.stretches {
                if apart(path, &subcircuit.place) {
                    continue;
                }
                if let Some(filed_as) = names.find(reference, name, way) {
                    return Some(if subcircuit.place.starts_with(path) {
                        filed_as.to_owned()
                    } else {
                        let scope = ConditionalNames::scope_of(subcircuit.subcircuit);
                        format!("{scope}::{name}")
                    });
                }
            }
        }
    }
    None
}

/// Whether two stretches stand in different branches of one block, so that no
/// instance has both.
fn apart(left: &BranchPath, right: &BranchPath) -> bool {
    left.iter().any(|(block, branch)| {
        right
            .iter()
            .any(|(other, taken)| other == block && taken != branch)
    })
}

/// The names a subcircuit's `.if` blocks declare.
#[derive(Debug, Clone)]
pub(crate) struct ConditionalNames {
    /// What a card names them under.
    pub(crate) scope: String,
    /// What each is in an instance whose branches do not declare it, where a
    /// subcircuit around this one does.
    otherwise: BTreeMap<(LocalReference, String), String>,
}

impl ConditionalNames {
    /// The scope the conditional names of `subcircuit` are named under.
    fn scope_of(subcircuit: &str) -> String {
        format!("{subcircuit}@if")
    }

    /// Gather the names that stand in a branch of the innermost of `around`.
    pub(crate) fn gather(around: &[Surrounding<'_>]) -> Self {
        let own = &around[0];
        let otherwise = own
            .stretches
            .iter()
            .filter(|(path, _)| !path.is_empty())
            .flat_map(|(_, names)| names.references())
            .filter_map(|(reference, name)| {
                let outside = resolve(around, 1, reference, &name)?;
                Some(((reference, name), outside))
            })
            .collect();
        Self {
            scope: Self::scope_of(own.subcircuit),
            otherwise,
        }
    }

    /// Whether `name` is written under a scope of conditional names: the
    /// scope and the name's own part.
    pub(crate) fn split(name: &str) -> Option<(&str, &str)> {
        name.rsplit_once("::")
            .filter(|(scope, _)| scope.ends_with("@if"))
    }
}

/// What the names a deck's cards write can be, in one instance or another:
/// each is itself, unless an `.if` branch that each instance decides declares
/// it.
pub struct PossibleNames<'a> {
    /// The bodies whose branches declare names, by the scope of those names.
    bodies: FxHashMap<&'a str, (&'a SubcircuitBody, &'a ConditionalNames)>,
}

impl<'a> PossibleNames<'a> {
    pub(crate) fn of(subcircuits: &'a [SubcircuitDef]) -> Self {
        let mut bodies = FxHashMap::default();
        for body in subcircuits.iter().map(|definition| &definition.body) {
            if let Some(names) = body.conditional_names.as_deref() {
                bodies.entry(names.scope.as_str()).or_insert((body, names));
            }
        }
        Self { bodies }
    }

    /// Everything the X line master `name` can be.
    pub fn masters<'n>(&self, name: &'n str) -> Vec<&'n str>
    where
        'a: 'n,
    {
        self.meanings(LocalReference::Master, name)
    }

    /// Everything `name` can be to a card that looks it up as `reference`.
    pub(crate) fn meanings<'n>(&self, reference: LocalReference, name: &'n str) -> Vec<&'n str>
    where
        'a: 'n,
    {
        let conditional = ConditionalNames::split(name)
            .and_then(|(scope, local)| Some((*self.bodies.get(scope)?, local)));
        let Some(((body, names), local)) = conditional else {
            return vec![name];
        };
        let mut found = body
            .cards()
            .flat_map(|cards| {
                (0..LocalNames::WAYS).filter_map(|way| cards.declared.find(reference, local, way))
            })
            .collect::<Vec<_>>();
        let asked = (reference, local.to_owned());
        found.extend(match names.otherwise.get(&asked) {
            Some(outside) => self.meanings(reference, outside),
            None => vec![local],
        });
        found
    }
}

/// `name`, the name of a definition, without what tells the definitions of
/// two `.if` branches apart: the line each branch is opened at.
pub fn name_without_branches(name: &str) -> Cow<'_, str> {
    if let Some((_, local)) = ConditionalNames::split(name) {
        return Cow::Borrowed(local);
    }
    let mut shown = String::new();
    let mut rest = name;
    while let Some((before, after)) = rest.split_once('@') {
        let end = after.find(|c: char| !(c.is_ascii_digit() || c == '_'));
        let end = end.unwrap_or(after.len());
        shown.push_str(before);
        if end == 0 || !(after[end..].starts_with('.') || after[end..].starts_with("::")) {
            shown.push('@');
            rest = after;
        } else {
            rest = &after[end..];
        }
    }
    if shown.is_empty() {
        return Cow::Borrowed(name);
    }
    shown.push_str(rest);
    Cow::Owned(shown)
}

/// What the names a subcircuit's branches declare are in one instance.
#[derive(Debug)]
pub(crate) struct TakenNames<'a> {
    pub(crate) names: &'a ConditionalNames,
    /// The declarations of the stretches the instance takes, in order.
    pub(crate) declared: Vec<&'a LocalNames>,
}

impl TakenNames<'_> {
    /// What `name` is to a card that looks it up as `reference`.
    fn meaning(&self, reference: LocalReference, name: &str) -> String {
        (0..LocalNames::WAYS)
            .find_map(|way| {
                self.declared
                    .iter()
                    .find_map(|names| names.find(reference, name, way))
            })
            .or_else(|| {
                let asked = (reference, name.to_owned());
                self.names.otherwise.get(&asked).map(String::as_str)
            })
            .unwrap_or(name)
            .to_owned()
    }
}

/// Replace each name `element` writes under the scope of one of `instances`,
/// the subcircuits being expanded, by what the name is there.
pub(crate) fn bind_taken_names(element: &mut Element, instances: &[TakenNames<'_>]) {
    for (reference, name) in local_names_mut(&mut element.kind) {
        while let Some((scope, local)) = ConditionalNames::split(name)
            && let Some(taken) = instances.iter().find(|taken| taken.names.scope == scope)
        {
            *name = taken.meaning(reference, local);
        }
    }
}

/// Each name an element's card looks up among the models and subcircuits
/// around it.
pub(crate) fn local_names_mut(kind: &mut ElementKind) -> Vec<(LocalReference, &mut String)> {
    let model = LocalReference::Model(element_model_family(kind));
    match kind {
        ElementKind::Subcircuit { subckt_name, .. } => vec![(LocalReference::Master, subckt_name)],
        ElementKind::Resistor { model: name, .. }
        | ElementKind::Capacitor { model: name, .. }
        | ElementKind::Inductor { model: name, .. }
        | ElementKind::TransmissionLine { model: name, .. }
        | ElementKind::NPort { model: name, .. }
        | ElementKind::Coupling { model: name, .. } => {
            name.iter_mut().map(|name| (model, name)).collect()
        }
        ElementKind::JilesAthertonInductor { model: name, .. }
        | ElementKind::Diode { model: name, .. }
        | ElementKind::Bjt { model: name, .. }
        | ElementKind::Mosfet { model: name, .. }
        | ElementKind::Jfet { model: name, .. }
        | ElementKind::Mesfet { model: name, .. }
        | ElementKind::XyceMemristor { model: name, .. }
        | ElementKind::VSwitch { model: name, .. }
        | ElementKind::ISwitch { model: name, .. } => vec![(model, name)],
        ElementKind::Xspice {
            model: name,
            pspice_u_timing,
            ..
        } => {
            // The timing and I/O models a U line names inside a subcircuit
            // are the subcircuit's own where it defines them.
            let timing = pspice_u_timing.iter_mut().flat_map(|timing| {
                [&mut timing.timing_model, &mut timing.io_model]
                    .into_iter()
                    .flatten()
            });
            std::iter::once(name)
                .chain(timing)
                .map(|name| (model, name))
                .collect()
        }
        _ => Vec::new(),
    }
}
