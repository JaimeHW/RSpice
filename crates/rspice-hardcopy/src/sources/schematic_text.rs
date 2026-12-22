//! Where a printed schematic letters its text, in world units.
//!
//! Every position comes from the canvas's own layout
//! (`rspice_design::schematic::label_layout`), so a name the canvas sets
//! clear of a part's body is set clear of it on paper too. The scene compiler
//! draws these runs and the content bounds hold them, so a label is never cut
//! off at the page's edge.

use rspice_design::schematic::{
    bus::{Bus, BusTap},
    component::instance_model_name,
    component_display::SchematicParameterLabelVisibility,
    component_type::ComponentType,
    label_layout::{self, LayoutPoint, LayoutRect, PlacedText, TextEdge, ValueClass},
    net_label::NetLabel,
    value_label::{cell_instance_value, component_value_label, value_pieces},
    wire::WireBridge,
};
use rspice_design_model::Point;

use super::SemanticComponent;

/// The type a run is set in: D1 section 11's text classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchematicTextClass {
    /// An instance name: Plex Sans, 10 wu.
    Name,
    /// An instance value: Plex Sans, 9 wu.
    Value,
    /// A bus declaration or a tap's bit slice: Plex Mono Medium, 9 wu.
    Slice,
    /// A net label's, an off-sheet connector's or a port's name: Plex Mono
    /// Medium, 11 wu.
    NetName,
    /// Where an off-sheet connector's partners stand, lettered after its
    /// tab: Plex Mono, 11 wu, in the dimmer ink of derived text.
    PartnerReference,
}

impl SchematicTextClass {
    /// The class's type size, in world units.
    pub const fn size_world(self) -> f32 {
        match self {
            Self::Name => label_layout::INSTANCE_NAME_WORLD,
            Self::Value => label_layout::INSTANCE_VALUE_WORLD,
            Self::Slice => label_layout::SMALL_TEXT_WORLD,
            Self::NetName | Self::PartnerReference => label_layout::NET_LABEL_FONT_WORLD,
        }
    }
}

/// One run of schematic text as the page sets it. A run of several lines
/// stacks them, as the canvas does.
#[derive(Debug, Clone, PartialEq)]
pub struct SchematicText {
    pub class: SchematicTextClass,
    pub placed: PlacedText,
    pub text: String,
    /// The run's size in hundredths of its class's: a value a drawing
    /// lettered in pieces sets each piece as large as the drawing did.
    pub size_percent: u16,
}

impl SchematicText {
    /// The run's type size, in world units.
    pub fn size_world(&self) -> f32 {
        self.class.size_world() * f32::from(self.size_percent) / 100.0
    }

    /// The box the run takes, in world units.
    pub fn bounds(&self) -> LayoutRect {
        label_layout::text_box(self.placed, &self.text, self.size_world())
    }
}

/// An instance's name and value where the canvas letters them, upright for
/// every turn and mirror: an authored cell's at its symbol's anchors, any
/// other part's clear of its turned body. Ground has none, and a name or
/// value the instance hides, or the canvas's label setting `labels` hides,
/// stays hidden.
pub fn instance_texts(
    semantic: &SemanticComponent,
    labels: SchematicParameterLabelVisibility,
) -> Vec<SchematicText> {
    let component = &semantic.component;
    if component.kind == ComponentType::Ground {
        return Vec::new();
    }
    // With its labels hidden the canvas letters nothing on a catalog part,
    // whatever the part itself asks.
    if semantic.resolved_symbol.is_none() && labels == SchematicParameterLabelVisibility::Hidden {
        return Vec::new();
    }
    let (name, value, value_text) = match &semantic.resolved_symbol {
        Some(document) => (
            label_layout::symbol_name_placement(component, document),
            label_layout::symbol_value_placement(component, document),
            cell_instance_value(component).into_owned(),
        ),
        None => {
            let layout = label_layout::instance_label_layout(
                LayoutPoint::new(component.pos.x as f32, component.pos.y as f32),
                1.0,
                component,
            );
            (
                layout.name,
                layout.value,
                component_value_label(component).into_owned(),
            )
        }
    };
    let visibility = labels;
    // The symbol can keep its name or its value off its instances.
    let (name_hidden, value_hidden) = semantic
        .resolved_symbol
        .as_ref()
        .map_or((false, false), |document| {
            (document.name_hidden, document.value_hidden)
        });
    let show_value = component.display_mode.show_value(visibility) && !value_hidden;
    let mut texts = Vec::with_capacity(2);
    if component.display_mode.show_name(visibility)
        && !name_hidden
        && !component.name.trim().is_empty()
    {
        texts.push(SchematicText {
            class: SchematicTextClass::Name,
            placed: name,
            text: component.name.clone(),
            size_percent: component.name_label_pos.size_percent(),
        });
    }
    // The model the part is bound to, where its symbol letters it.
    if let Some(document) = &semantic.resolved_symbol
        && component.display_mode.show_value(visibility)
        && let Some(placed) = label_layout::symbol_model_placement(component, document)
        && let Some(model) = instance_model_name(component)
    {
        texts.push(SchematicText {
            class: SchematicTextClass::Value,
            placed,
            text: model,
            size_percent: 100,
        });
    }
    let pieces = value_pieces(component)
        .filter(|_| label_layout::instance_value_class(component) == ValueClass::Value);
    if let Some(pieces) = pieces {
        if show_value {
            let origin = LayoutPoint::new(component.pos.x as f32, component.pos.y as f32);
            texts.extend(pieces.iter().filter_map(|piece| {
                Some(SchematicText {
                    class: SchematicTextClass::Value,
                    placed: piece.position.placed_text(origin, 1.0)?,
                    text: piece.text.clone(),
                    size_percent: piece.size_percent,
                })
                .filter(|text| !text.text.trim().is_empty())
            }));
        }
        return texts;
    }
    // A follower letters what it follows on the line under its values.
    let value_text = match &semantic.stimulus {
        Some(mark) if value_text.trim().is_empty() => mark.clone(),
        Some(mark) => format!("{value_text}\n{mark}"),
        None => value_text,
    };
    if show_value && !value_text.trim().is_empty() {
        texts.push(SchematicText {
            class: match label_layout::instance_value_class(component) {
                ValueClass::Value => SchematicTextClass::Value,
                ValueClass::NetName => SchematicTextClass::NetName,
            },
            placed: value,
            text: value_text,
            size_percent: component.value_label_pos.size_percent(),
        });
    }
    texts
}

/// A bus's declaration beside its last point, as the canvas letters it, so
/// the page says which signals the bus carries.
pub fn bus_declaration_text(bus: &Bus) -> Option<SchematicText> {
    Some(SchematicText {
        class: SchematicTextClass::Slice,
        placed: label_layout::bus_declaration_placement(bus)?,
        text: bus.declaration.as_ref()?.to_string(),
        size_percent: 100,
    })
}

/// The name of an imported wire that draws a bridge, where the drawing
/// lettered it.
pub fn wire_bridge_text(first: Point, bridge: &WireBridge) -> Option<SchematicText> {
    let origin = LayoutPoint::new(first.x as f32, first.y as f32);
    (!bridge.name.trim().is_empty()).then_some(())?;
    Some(SchematicText {
        class: SchematicTextClass::Name,
        placed: bridge.name_position.placed_text(origin, 1.0)?,
        text: bridge.name.clone(),
        size_percent: bridge.name_position.size_percent(),
    })
}

/// A net label's name standing on its corner, up and right of the
/// attachment mark, as the canvas hangs it.
pub fn net_label_text(label: &NetLabel) -> SchematicText {
    let layout = label_layout::net_label_layout(label);
    SchematicText {
        class: SchematicTextClass::NetName,
        placed: PlacedText {
            anchor: layout.corner,
            horizontal: TextEdge::Start,
            vertical: TextEdge::End,
            upward: layout.upward,
        },
        text: layout.name.to_owned(),
        size_percent: (layout.font_size / label_layout::NET_LABEL_FONT_WORLD * 100.0).round()
            as u16,
    }
}

/// Where an off-sheet connector's partners stand, `partners` such as
/// `[p2 B3]`, lettered as the canvas letters it: a tab's gap beyond its tab
/// (after it, or before a tab that leads its name), centred on it, at the
/// connector's name size. `None` for a label with no tab.
pub fn partner_reference_text(label: &NetLabel, partners: &str) -> Option<SchematicText> {
    let layout = label_layout::net_label_layout(label);
    let (tab, _) = layout.tab?;
    let (x, horizontal) = if label_layout::connector_tab_leads(label) {
        (
            tab.min.x - label_layout::CONNECTOR_TAB_GAP_WORLD,
            TextEdge::End,
        )
    } else {
        (
            tab.max.x + label_layout::CONNECTOR_TAB_GAP_WORLD,
            TextEdge::Start,
        )
    };
    Some(SchematicText {
        class: SchematicTextClass::PartnerReference,
        placed: PlacedText {
            anchor: LayoutPoint::new(x, (tab.min.y + tab.max.y) * 0.5),
            horizontal,
            vertical: TextEdge::Center,
            upward: false,
        },
        text: partners.to_owned(),
        size_percent: (label_layout::net_label_font_world(label)
            / label_layout::NET_LABEL_FONT_WORLD
            * 100.0)
            .round() as u16,
    })
}

/// Everything a net label draws, in world units: its attachment diamond,
/// its name, an off-sheet connector's tab and a supply symbol's strokes.
pub fn net_label_bounds(label: &NetLabel) -> [Option<LayoutRect>; 4] {
    let layout = label_layout::net_label_layout(label);
    let (x, y) = (label.pos.x as f32, label.pos.y as f32);
    let half = layout.diamond_half;
    [
        Some(LayoutRect {
            min: LayoutPoint::new(x - half, y - half),
            max: LayoutPoint::new(x + half, y + half),
        }),
        Some(net_label_text(label).bounds()),
        layout.tab.map(|(tab, _)| tab),
        label_layout::supply_glyph_rect(label),
    ]
}

/// A tap's bit slice beside its connection point, so the page says which
/// bit the tap carries.
pub fn tap_slice_text(tap: &BusTap) -> SchematicText {
    SchematicText {
        class: SchematicTextClass::Slice,
        placed: label_layout::tap_slice_placement(tap),
        text: tap.slice.to_string(),
        size_percent: 100,
    }
}
