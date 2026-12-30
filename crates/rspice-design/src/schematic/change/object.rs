//! One object of a drawing, of whatever kind, and what two people did to it.

use rspice_design_model::Point;
use rspice_design_model::design_management::SheetId;
use serde::{Deserialize, Serialize};

use super::super::bus::{Bus, BusTap};
use super::super::component::Component;
use super::super::design_note::DesignNote;
use super::super::document::SchematicDocument;
use super::super::documentation_shape::DocumentationShape;
use super::super::history::SchematicSnapshot;
use super::super::net_label::{Junction, NetLabel};
use super::super::probe::SchematicProbe;
use super::super::wire::Wire;
use crate::fast_hash::{FastMap, FastSet};

/// An object on the page it is on. A drawing whose pages the project does not
/// count has none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Placed {
    pub object: DrawnObject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<SheetId>,
}

/// What an object of one kind says of itself.
///
/// Where it stands and what it connects there is one thing, which nobody can
/// take over in halves; each other field is a thing of its own.
pub(in crate::schematic) trait Drawn: Clone + PartialEq + Sized {
    fn id(&self) -> u64;
    fn wrap(self) -> DrawnObject;
    fn unwrap_ref(object: &DrawnObject) -> Option<&Self>;
    fn stands_like(&self, other: &Self) -> bool;
    fn stand_like(&mut self, other: &Self);
    /// Take over what somebody made of `found` when they left it as `left`.
    /// What they did not touch stays as it is here.
    fn take_over(&mut self, found: &Self, left: &Self);
}

/// Every field of a kind is named here, so that a field added to it does not
/// compile until it says to which part of the object it belongs.
macro_rules! drawn {
    ($kind:ident as $variant:ident $(($boxed:ident))? {
        stands: [$($stands:ident),+ $(,)?],
        says: [$($says:ident),* $(,)?] $(,)?
    }) => {
        impl $crate::schematic::change::object::Drawn for $kind {
            fn id(&self) -> u64 {
                self.id
            }

            fn wrap(self) -> $crate::schematic::change::DrawnObject {
                $crate::schematic::change::DrawnObject::$variant($($boxed::new)?(self))
            }

            fn unwrap_ref(object: &$crate::schematic::change::DrawnObject) -> Option<&Self> {
                match object {
                    $crate::schematic::change::DrawnObject::$variant(object) => Some(object),
                    _ => None,
                }
            }

            fn stands_like(&self, other: &Self) -> bool {
                true $(&& self.$stands == other.$stands)+
            }

            fn stand_like(&mut self, other: &Self) {
                $(self.$stands.clone_from(&other.$stands);)+
            }

            fn take_over(&mut self, found: &Self, left: &Self) {
                let Self { id: _, $($stands: _,)+ $($says: _,)* } = left;
                if !found.stands_like(left) {
                    self.stand_like(left);
                }
                $(if found.$says != left.$says {
                    self.$says.clone_from(&left.$says);
                })*
            }
        }
    };
}
pub(in crate::schematic) use drawn;

drawn!(Wire as Wire { stands: [points], says: [bridge] });
drawn!(Bus as Bus { stands: [points], says: [declaration] });
drawn!(BusTap as BusTap {
    stands: [bus_id, bus_point, connection_point, orientation],
    says: [slice],
});
drawn!(Junction as Junction { stands: [pos], says: [] });
drawn!(NetLabel as NetLabel {
    stands: [pos],
    says: [name, kind, side, text_offset, drawing],
});
drawn!(DesignNote as DesignNote {
    stands: [pos],
    says: [kind, text, layer, text_size_percent, anchor_mark_hidden, lettering, align],
});
drawn!(DocumentationShape as DocumentationShape {
    stands: [geometry],
    says: [layer, style],
});
drawn!(SchematicProbe as Probe {
    stands: [position, flag_stem],
    says: [
        reference,
        source_expression,
        plan_id,
        saved_output_id,
        enabled,
        plot_on_materialization,
        difference_end,
    ],
});

/// Everything that is written once for each kind of object: `$each` gets the
/// kind, its name here and its list in a drawing.
macro_rules! kinds {
    ($each:ident) => {
        $each! {
            Component Component components,
            Wire Wire wires,
            Bus Bus buses,
            BusTap BusTap bus_taps,
            Junction Junction junctions,
            NetLabel NetLabel net_labels,
            DesignNote DesignNote design_notes,
            DocumentationShape DocumentationShape documentation_shapes,
            SchematicProbe Probe probes,
        }
    };
}
pub(super) use kinds;

/// An object of a drawing, of whatever kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawnObject {
    Component(Box<Component>),
    Wire(Wire),
    Bus(Bus),
    BusTap(BusTap),
    Junction(Junction),
    NetLabel(NetLabel),
    DesignNote(DesignNote),
    DocumentationShape(DocumentationShape),
    Probe(SchematicProbe),
}

macro_rules! objects {
    ($($kind:ident $variant:ident $list:ident,)+) => {
        impl DrawnObject {
            pub fn id(&self) -> u64 {
                match self {
                    $(Self::$variant(object) => object.id,)+
                }
            }

            /// Whether both are of one kind and stand in one place alike.
            pub fn stands_like(&self, other: &Self) -> bool {
                match (self, other) {
                    $((Self::$variant(this), Self::$variant(other)) => this.stands_like(other),)+
                    _ => false,
                }
            }

            /// Stand as `other` does. An object of another kind changes
            /// nothing.
            pub fn stand_like(&mut self, other: &Self) {
                match (self, other) {
                    $((Self::$variant(this), Self::$variant(other)) => this.stand_like(other),)+
                    _ => {}
                }
            }

            /// Take over what somebody made of `found` when they left it as
            /// `left`; what they did not touch stays as it is here.
            pub fn take_over(&mut self, found: &Self, left: &Self) {
                match (self, found, left) {
                    $((
                        Self::$variant(this),
                        Self::$variant(found),
                        Self::$variant(left),
                    ) => this.take_over(found, left),)+
                    (this, _, left) => *this = left.clone(),
                }
            }
        }

        /// The lists of objects that a drawing has.
        #[derive(Debug, Clone, Copy)]
        pub(in crate::schematic) struct Lists<'a> {
            $(pub $list: &'a [$kind],)+
        }

        pub(in crate::schematic) struct ListsMut<'a> {
            $(pub $list: &'a mut Vec<$kind>,)+
        }

        impl<'a> From<&'a SchematicDocument> for Lists<'a> {
            fn from(drawing: &'a SchematicDocument) -> Self {
                Self { $($list: &drawing.$list,)+ }
            }
        }

        impl<'a> From<&'a SchematicSnapshot> for Lists<'a> {
            fn from(drawing: &'a SchematicSnapshot) -> Self {
                Self { $($list: &drawing.$list,)+ }
            }
        }

        impl<'a> From<&'a mut SchematicDocument> for ListsMut<'a> {
            fn from(drawing: &'a mut SchematicDocument) -> Self {
                Self { $($list: &mut drawing.$list,)+ }
            }
        }

        impl<'a> From<&'a mut SchematicSnapshot> for ListsMut<'a> {
            fn from(drawing: &'a mut SchematicSnapshot) -> Self {
                Self { $($list: &mut drawing.$list,)+ }
            }
        }

        impl Lists<'_> {
            pub fn ids(self) -> FastSet<u64> {
                let mut ids = FastSet::default();
                $(ids.extend(self.$list.iter().map(|object| object.id));)+
                ids
            }

            /// The objects that `other` does not have, or that stand
            /// otherwise there.
            pub fn not_standing_in(self, other: Lists<'_>) -> FastMap<u64, DrawnObject> {
                let mut found = FastMap::default();
                $({
                    let there: FastMap<u64, &$kind> =
                        other.$list.iter().map(|object| (object.id, object)).collect();
                    for object in self.$list {
                        let stands = there
                            .get(&object.id)
                            .is_some_and(|there| there.stands_like(object));
                        if !stands {
                            found.insert(object.id, object.clone().wrap());
                        }
                    }
                })+
                found
            }

            /// The objects with the `wanted` ids, as they are now.
            pub fn find(self, wanted: &FastSet<u64>) -> FastMap<u64, DrawnObject> {
                let mut found = FastMap::default();
                $(for object in self.$list {
                    if wanted.contains(&object.id) {
                        found.insert(object.id, object.clone().wrap());
                    }
                })+
                found
            }
        }
    };
}
kinds!(objects);

/// The pins of the parts whose symbol only a library has, in the symbol's own
/// frame.
pub(in crate::schematic) type LibraryPins = FastMap<u64, Vec<Point>>;

/// Where an object can be connected: at its points, and along its line.
pub(in crate::schematic) struct Reach<'a> {
    points: Vec<Point>,
    along: Option<&'a [Point]>,
}

impl<'a> Reach<'a> {
    pub fn of(object: &'a DrawnObject, library: &LibraryPins) -> Self {
        let line = |points: &'a [Point]| Self {
            points: points.to_vec(),
            along: Some(points),
        };
        let points = |points: Vec<Point>| Self {
            points,
            along: None,
        };
        match object {
            DrawnObject::Component(part) => points(match library.get(&part.id) {
                Some(pins) => (pins.iter())
                    .map(|pin| {
                        let pin = part.transform_point(*pin);
                        Point::new(
                            part.pos.x.saturating_add(pin.x),
                            part.pos.y.saturating_add(pin.y),
                        )
                    })
                    .collect(),
                None => (part.terminal_positions().into_iter())
                    .map(|(_, pin)| pin)
                    .collect(),
            }),
            DrawnObject::Wire(wire) => line(&wire.points),
            DrawnObject::Bus(bus) => line(&bus.points),
            DrawnObject::BusTap(tap) => points(vec![tap.bus_point, tap.connection_point]),
            DrawnObject::Junction(dot) => points(vec![dot.pos]),
            DrawnObject::NetLabel(label) => points(vec![label.pos]),
            DrawnObject::Probe(probe) => points(vec![probe.position]),
            DrawnObject::DesignNote(_) | DrawnObject::DocumentationShape(_) => points(Vec::new()),
        }
    }

    fn holds(&self, point: Point) -> bool {
        self.points.contains(&point)
            || self.along.is_some_and(|line| {
                line.windows(2).any(|ends| {
                    super::super::wire::WireSegment::new(ends[0], ends[1]).contains_point(point)
                })
            })
    }

    fn meets_at(&self, other: &Reach<'_>, point: Point) -> bool {
        (self.points.contains(&point) && other.holds(point))
            || (other.points.contains(&point) && self.holds(point))
    }

    /// Whether this meets the other as it is `now` anywhere that it would not
    /// meet it `then`.
    pub fn comes_off(&self, now: &Reach<'_>, then: Option<&Reach<'_>>) -> bool {
        (self.points.iter().chain(&now.points)).any(|&point| {
            self.meets_at(now, point) && !then.is_some_and(|then| self.meets_at(then, point))
        })
    }
}
