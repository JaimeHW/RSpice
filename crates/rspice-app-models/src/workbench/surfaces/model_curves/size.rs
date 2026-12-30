//! The size a transistor's curves are measured at.
//!
//! A card says how a transistor of any size behaves, so its curves are those
//! of one size, which the strip above them names and the reader sets there.
//! Until they do it is the size of a part of the design that runs the card,
//! else the least the card is for, else the one an instance that names none
//! has.

use std::collections::HashSet;
use std::sync::Arc;

use rspice_model_library::{BindableModel, ModelLevel, model_bin_family};
use rspice_vocabulary::quantity::parse_engineering_value;

use super::super::workspace::catalog::{Catalog, by_drawing};
use crate::state::model_library::{DeviceModel, ModelLibrary, ModelType};
use crate::workbench::app_state::Model;

/// A transistor's size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceSize {
    /// Whether its width is a number of fins.
    pub fins: bool,
    /// Its channel's width in metres, or how many fins it has.
    pub width: f64,
    /// Its channel's length in metres.
    pub length: f64,
}

impl DeviceSize {
    /// The size `card` is measured at before the reader sets one, where a
    /// part of the design gives `given`.
    pub(super) fn at_first(card: &DeviceModel, given: Option<GivenSize>) -> Self {
        let unnamed = unnamed(card.level);
        let given = given.unwrap_or_default();
        let parameter = |name: &str| card.parameters.get(name).copied();
        let first = |given: Option<f64>,
                     (least, most): (Option<f64>, Option<f64>),
                     own: Option<f64>,
                     unnamed: f64| {
            let positive = |value: Option<f64>| value.filter(|value| *value > 0.0);
            given.unwrap_or_else(|| {
                let first = positive(least).or(positive(own)).unwrap_or(unnamed);
                positive(most).map_or(first, |most| first.min(most))
            })
        };
        Self {
            fins: unnamed.fins,
            width: if unnamed.fins {
                let range = (parameter("nfinmin"), parameter("nfinmax"));
                first(given.fins, range, parameter("nfin"), unnamed.width)
            } else {
                let range = (card.w_min, card.w_max);
                first(given.width, range, parameter("w"), unnamed.width)
            },
            length: first(
                given.length,
                (card.l_min, card.l_max),
                parameter("l"),
                unnamed.length,
            ),
        }
    }

    /// The size as an instance's line writes it.
    pub(super) fn on_instance(self) -> String {
        let width = if self.fins { "NFIN" } else { "W" };
        format!("{width}={:e} L={:e}", self.width, self.length)
    }

    /// The size in bits, for a key that moves when it does.
    pub(super) fn bits(self) -> [u64; 2] {
        [self.width, self.length].map(f64::to_bits)
    }
}

/// The size of an instance that names none, by what its model gives it. A
/// silicon-on-insulator transistor has the size one is placed with: at the
/// size its model gives it, it does not converge.
fn unnamed(level: ModelLevel) -> DeviceSize {
    let (width, length) = match level {
        ModelLevel::BsimCmg => (1.0, 30.0e-9),
        ModelLevel::BsimSoi => (1.0e-6, 180.0e-9),
        ModelLevel::BsimImg => (1.0e-6, 30.0e-9),
        ModelLevel::LUtsoi => (1.0e-6, 1.0e-6),
        ModelLevel::Bsim3v3 | ModelLevel::Bsim4 | ModelLevel::HiSim => (5.0e-6, 5.0e-6),
        ModelLevel::BsimBulk | ModelLevel::Psp | ModelLevel::Ekv => (10.0e-6, 10.0e-6),
        ModelLevel::Mvsg => (180.0e-6, 250.0e-9),
        ModelLevel::Hemt => (200.0e-6, 250.0e-9),
        _ => (100.0e-6, 100.0e-6),
    };
    DeviceSize {
        fins: level == ModelLevel::BsimCmg,
        width,
        length,
    }
}

/// Whether an instance of `card` is given a width and a length: a MOSFET's
/// is, and a power MOSFET's card is one of a single size.
pub(super) fn is_sized(card: &DeviceModel) -> bool {
    matches!(card.model_type, ModelType::Nmos | ModelType::Pmos) && card.level != ModelLevel::Vdmos
}

/// The transistor `card` of `library` is a size bin of, which an instance
/// names to run the bin its size falls in; `None` for a card of its own.
pub(super) fn family_of<'a>(library: &'a ModelLibrary, card: &str) -> Option<BindableModel<'a>> {
    model_bin_family(card)
        .and_then(|family| library.bin_family(family))
        .map(BindableModel::Family)
}

/// The size a part of the design gives its transistor, as far as it gives
/// one.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct GivenSize {
    width: Option<f64>,
    fins: Option<f64>,
    length: Option<f64>,
}

impl GivenSize {
    /// The size in bits, for a key that moves when it does.
    pub(super) fn bits(self) -> [Option<u64>; 3] {
        [self.width, self.fins, self.length].map(|value| value.map(f64::to_bits))
    }

    /// The size `params` give, where each of its dimensions is a number and
    /// `runs` has a card for it.
    fn of(params: &str, runs: &BindableModel<'_>) -> Option<Self> {
        let written = crate::state::parse_params_string(params);
        let number = |names: &[&str]| match names.iter().find_map(|name| written.get(*name)) {
            None => Some(None),
            Some(text) => parse_engineering_value(text)
                .ok()
                .filter(|value| value.is_finite() && *value > 0.0)
                .map(Some),
        };
        let given = Self {
            width: number(&["w", "width"])?,
            fins: number(&["nfin"])?,
            length: number(&["l", "length"])?,
        };
        (given != Self::default() && runs.holds(given.length, given.width, given.fins))
            .then_some(given)
    }

    /// The size the first part of `model`'s design that runs `runs` of
    /// `library` gives it.
    fn in_design(
        model: &Model,
        index: &Catalog,
        library: &str,
        runs: &BindableModel<'_>,
    ) -> Option<Self> {
        let part = index.part_named(library, runs.name())?;
        by_drawing(&part.used_by).find_map(|users| {
            let drawing = model.drawing(&users[0].drawn_in.cell_view)?;
            let users = users.iter().map(|user| user.id).collect::<HashSet<_>>();
            let mut placed = drawing.document.components.iter();
            placed.find_map(|component| {
                let uses = users.contains(&component.id);
                uses.then(|| Self::of(&component.params, runs)).flatten()
            })
        })
    }
}

/// The size a part of the design gives the transistor `part`, looked up
/// again only when the design or its model files change.
#[derive(Debug, Clone)]
pub(super) struct InDesign {
    pub(super) part: u64,
    index: Arc<Catalog>,
    pub(super) given: Option<GivenSize>,
}

impl InDesign {
    /// Look `part` up in `model`'s design, unless `held` still says it.
    pub(super) fn looked_up<'a>(
        held: Option<Self>,
        part: u64,
        model: &Model,
        library: &str,
        runs: impl FnOnce() -> Option<BindableModel<'a>>,
    ) -> Self {
        let index = model.parts_index();
        held.filter(|held| held.part == part && Arc::ptr_eq(&held.index, &index))
            .unwrap_or_else(|| Self {
                part,
                given: runs().and_then(|runs| GivenSize::in_design(model, &index, library, &runs)),
                index,
            })
    }
}
