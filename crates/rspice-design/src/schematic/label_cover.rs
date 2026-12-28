//! The net names an edit drew something new on.
//!
//! What an edit carries whole takes along all that stood on it: a name beside
//! a part both moved is as clear as it was. Only what went another way than
//! the name, or was drawn anew, can have come to stand on it, so only near
//! that are names looked at.

use super::component::Component;
use super::ink;
use super::label_layout::{LayoutPoint, LayoutRect};
use super::label_room::{Name, SheetInk, name_reach};
use super::label_side::LabelGround;
use super::net_label::NetLabel;
use crate::fast_hash::FastMap;
use crate::resolved_symbol::ResolvedCellSymbol;
use rspice_design_model::Point;

/// How far an edit carried an object whole; `None` for one it drew anew.
type Carried = Option<Point>;

/// How far an edit carried each object of a drawing.
pub(super) struct Carriage {
    /// What most of the drawing did: stayed, or went along with a move.
    most: Carried,
    /// The objects that did anything else.
    others: FastMap<u64, Carried>,
}

impl Carriage {
    pub(super) fn between(before: LabelGround<'_>, after: LabelGround<'_>) -> Self {
        let mut all = FastMap::default();
        note(
            &mut all,
            before.components.iter().map(|part| (part.id, part)),
            after.components.iter().map(|part| (part.id, part)),
            |was, now| was.is_drawn_as(now).then(|| now.pos - was.pos),
        );
        note(
            &mut all,
            before.wires.iter().map(|wire| (wire.id, &wire.points)),
            after.wires.iter().map(|wire| (wire.id, &wire.points)),
            |was, now| {
                let by = *now.first()? - *was.first()?;
                let alike = was.len() == now.len();
                let whole = was.iter().zip(now).all(|(was, now)| *was + by == *now);
                (alike && whole).then_some(by)
            },
        );
        note(
            &mut all,
            before.junctions.iter().map(|dot| (dot.id, dot)),
            after.junctions.iter().map(|dot| (dot.id, dot)),
            |was, now| Some(now.pos - was.pos),
        );
        note(
            &mut all,
            before.net_labels.iter().map(|label| (label.id, label)),
            after.net_labels.iter().map(|label| (label.id, label)),
            |was, now| {
                let alike = (&was.name, was.kind, was.side, &was.drawing)
                    == (&now.name, now.kind, now.side, &now.drawing);
                alike.then(|| now.pos - was.pos)
            },
        );
        // Few of these stand on a sheet: one that is not as it was counts as
        // drawn anew.
        note(
            &mut all,
            before.buses.iter().map(|bus| (bus.id, bus)),
            after.buses.iter().map(|bus| (bus.id, bus)),
            |_, _| None,
        );
        note(
            &mut all,
            before.bus_taps.iter().map(|tap| (tap.id, tap)),
            after.bus_taps.iter().map(|tap| (tap.id, tap)),
            |_, _| None,
        );
        note(
            &mut all,
            before.design_notes.iter().map(|note| (note.id, note)),
            after.design_notes.iter().map(|note| (note.id, note)),
            |_, _| None,
        );
        note(
            &mut all,
            before.documentation_shapes.iter().map(|it| (it.id, it)),
            after.documentation_shapes.iter().map(|it| (it.id, it)),
            |_, _| None,
        );
        note(
            &mut all,
            before.probes.iter().map(|probe| (probe.id, probe)),
            after.probes.iter().map(|probe| (probe.id, probe)),
            |_, _| None,
        );
        let mut counts: FastMap<Point, usize> = FastMap::default();
        for by in all.values().flatten() {
            *counts.entry(*by).or_default() += 1;
        }
        let most = counts
            .into_iter()
            .max_by_key(|&(by, count)| (count, by == Point::origin()));
        let most = most.map(|(by, _)| by);
        all.retain(|_, by| *by != most || by.is_none());
        Self { most, others: all }
    }

    fn of(&self, id: u64) -> Carried {
        self.others.get(&id).copied().unwrap_or(self.most)
    }

    /// A box that holds all that did not go with the rest, as `after` draws
    /// it; `None` when everything did.
    pub(super) fn reach<'s>(
        &self,
        after: LabelGround<'_>,
        symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> Option<LayoutRect> {
        if self.others.is_empty() {
            return None;
        }
        let hidden = |id: u64| !self.others.contains_key(&id) || (after.hidden)(id);
        let ground = LabelGround {
            hidden: &hidden,
            ..after
        };
        let everywhere = LayoutRect {
            min: LayoutPoint::new(f32::NEG_INFINITY, f32::NEG_INFINITY),
            max: LayoutPoint::new(f32::INFINITY, f32::INFINITY),
        };
        SheetInk::of(ground, symbol, everywhere).reach()
    }

    /// The names of `now` that something came to stand on: something near
    /// them went another way than they did, they cover it, and they covered
    /// nothing `before`.
    pub(super) fn covered<'n, 'd, 's, S>(
        &self,
        before: LabelGround<'_>,
        now: &'n SheetInk<'d, S>,
        symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> Vec<&'n Name<'d>>
    where
        S: Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    {
        let meets_another = |label: &NetLabel| {
            let own = self.of(label.id);
            now.ids_near(name_reach(label))
                .any(|id| id != label.id && (own.is_none() || self.of(id) != own))
        };
        let mut covered = (now.names().iter())
            .filter(|name| meets_another(name.label) && !now.is_clear(name.label, name.label.side))
            .collect::<Vec<_>>();
        if covered.is_empty() {
            return covered;
        }
        let stood: FastMap<u64, &NetLabel> =
            before.labels().map(|label| (label.id, label)).collect();
        let was = |name: &&Name<'_>| stood.get(&name.label.id).copied();
        let Some(reach) = (covered.iter().filter_map(was))
            .map(name_reach)
            .reduce(ink::joined)
        else {
            return Vec::new();
        };
        let then = SheetInk::of(before, symbol, reach);
        covered.retain(|name| was(name).is_some_and(|was| then.is_clear(was, was.side)));
        covered
    }
}

/// Note how far each object of `after` was carried, `by` telling it for one
/// that is not as it was.
fn note<'d, T: PartialEq + 'd>(
    all: &mut FastMap<u64, Carried>,
    before: impl Iterator<Item = (u64, &'d T)>,
    after: impl Iterator<Item = (u64, &'d T)>,
    by: impl Fn(&T, &T) -> Carried,
) {
    let before: FastMap<u64, &T> = before.collect();
    all.extend(after.map(|(id, now)| {
        let carried = before.get(&id).and_then(|was| {
            if *was == now {
                Some(Point::origin())
            } else {
                by(was, now)
            }
        });
        (id, carried)
    }));
}
