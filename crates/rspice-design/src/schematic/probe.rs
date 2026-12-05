//! Durable schematic probe flags.
//!
//! A probe flag is authored canvas intent: it retains where the user placed
//! the crosshair and, when resolved, the exact raw output expression it owns.
//! Unbound flags deliberately carry no fabricated electrical expression.

use serde::{Deserialize, Serialize};

use rspice_design_model::Point;

use super::label_layout::{LINE_BOX_EM, LayoutPoint, LayoutRect, SMALL_TEXT_WORLD};

fn enabled_by_default() -> bool {
    true
}

fn default_flag_stem() -> Point {
    PROBE_FLAG_STEM
}

fn is_default_flag_stem(stem: &Point) -> bool {
    *stem == PROBE_FLAG_STEM
}

pub const MAX_SCHEMATIC_PROBE_REFERENCE_LEN: usize = 256;
const PROBE_CROSSHAIR_HALF_SPAN: i32 = 13;
const PROBE_LABEL_ADVANCE: i32 = 7;
/// The advance of one label character as the canvas draws it: monospace at
/// the small text size.
pub const PROBE_LABEL_GLYPH_ADVANCE: f32 = 6.7 * SMALL_TEXT_WORLD / 11.0;
/// Where a flag's stem ends unless the drawing leaves no room there, from
/// the probe's dot: up and to the right.
pub const PROBE_FLAG_STEM: Point = Point::new(6, -8);
/// The room a flag's tag leaves round its name, in world units.
pub const PROBE_TAG_PAD: LayoutPoint = LayoutPoint::new(3.0, 1.0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchematicProbe {
    pub id: u64,
    pub position: Point,
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_expression: Option<String>,
    /// Plan/output identity that makes this marker an executable output
    /// request rather than a decorative annotation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<rspice_vocabulary::product::SimulationPlanId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_output_id: Option<rspice_vocabulary::product::SavedOutputId>,
    /// Disabled probes remain authored on the sheet but do not request future
    /// materialization. Legacy probes migrate enabled.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// Whether a newly materialized quantity should be shown initially.
    #[serde(default = "enabled_by_default")]
    pub plot_on_materialization: bool,
    /// The end of a two-net probe this marker is, when it is one. It saves
    /// its net as any probe does; the voltage between the ends is what is
    /// plotted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difference_end: Option<DifferenceEnd>,
    /// Where the flag's stem ends, from the dot, in world units: chosen
    /// where the flag is made, in the free room nearest the dot. The tag
    /// hangs from that point away from the dot (see [`flag_tag_at`]).
    #[serde(
        default = "default_flag_stem",
        skip_serializing_if = "is_default_flag_stem"
    )]
    pub flag_stem: Point,
}

/// The tag of a flag whose dot is at `dot` and whose stem ends `stem` from
/// it, holding a name `text` big, in world units: it hangs from the stem's
/// end on the side away from the dot, to the right of it unless the stem
/// leans left, and above it unless the stem leans down.
#[must_use]
pub fn flag_tag_at(dot: Point, stem: Point, text: LayoutPoint) -> LayoutRect {
    let end = LayoutPoint::new((dot.x + stem.x) as f32, (dot.y + stem.y) as f32);
    let width = text.x + 2.0 * PROBE_TAG_PAD.x;
    let height = text.y + 2.0 * PROBE_TAG_PAD.y;
    let (min_x, max_x) = if stem.x < 0 {
        (end.x - width, end.x)
    } else {
        (end.x, end.x + width)
    };
    let (min_y, max_y) = if stem.y > 0 {
        (end.y, end.y + height)
    } else {
        (end.y - height, end.y)
    };
    LayoutRect {
        min: LayoutPoint::new(min_x, min_y),
        max: LayoutPoint::new(max_x, max_y),
    }
}

/// The size of a flag's name `label_characters` long, in world units, as
/// the canvas letters it: monospace at the small text size.
#[must_use]
pub fn flag_text_size(label_characters: usize) -> LayoutPoint {
    LayoutPoint::new(
        label_characters as f32 * PROBE_LABEL_GLYPH_ADVANCE,
        SMALL_TEXT_WORLD * LINE_BOX_EM,
    )
}

/// Which end of a two-net probe a marker is: the net the voltage is read
/// on, or the net it is read against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DifferenceEnd {
    Plus,
    Minus,
}

impl SchematicProbe {
    pub fn new(
        id: u64,
        position: Point,
        reference: impl Into<String>,
        source_expression: Option<String>,
    ) -> Result<Self, String> {
        let probe = Self {
            id,
            position,
            reference: reference.into(),
            source_expression,
            plan_id: None,
            saved_output_id: None,
            enabled: true,
            plot_on_materialization: true,
            difference_end: None,
            flag_stem: PROBE_FLAG_STEM,
        };
        probe.validate()?;
        Ok(probe)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.id == 0 {
            return Err("probe identity must not be zero".to_owned());
        }
        let reference = self.reference.trim();
        if reference.is_empty() {
            return Err("probe reference is required".to_owned());
        }
        if reference.chars().count() > MAX_SCHEMATIC_PROBE_REFERENCE_LEN {
            return Err(format!(
                "probe reference exceeds {MAX_SCHEMATIC_PROBE_REFERENCE_LEN} characters"
            ));
        }
        if reference.chars().any(char::is_control) {
            return Err("probe reference contains a control character".to_owned());
        }
        if let Some(expression) = &self.source_expression {
            let expression = expression.trim();
            rspice_vocabulary::raw_probe::validate_raw_probe(expression)
                .map_err(|error| format!("probe source expression is invalid: {error}"))?;
        }
        Ok(())
    }

    pub fn bind_saved_output(
        &mut self,
        plan_id: rspice_vocabulary::product::SimulationPlanId,
        saved_output_id: rspice_vocabulary::product::SavedOutputId,
    ) {
        self.plan_id = Some(plan_id);
        self.saved_output_id = Some(saved_output_id);
    }

    /// Conservative authored-space bounds used for fit, culling and
    /// hardcopy policy, where a box too large costs nothing. The canvas font
    /// scales with the drawing, so its advance is stable in schematic
    /// coordinates.
    #[must_use]
    pub fn world_bounds(&self) -> (Point, Point) {
        // Status copy (for example, "pending next run") is painted beside
        // the reference. Reserve its maximum advance so fit/culling cannot
        // clip a probe merely because its runtime state changed.
        let label_characters = self.reference.chars().count().saturating_add(22);
        let advance = LayoutPoint::new(
            label_characters as f32 * PROBE_LABEL_ADVANCE as f32,
            SMALL_TEXT_WORLD * LINE_BOX_EM,
        );
        self.bounds_with_tag(flag_tag_at(self.position, self.flag_stem, advance))
    }

    /// The bounds of what the canvas draws: the crosshair, and beside it a
    /// label `label_characters` long (the reference, with any status the
    /// host paints after it).
    #[must_use]
    pub fn drawn_bounds(&self, label_characters: usize) -> (Point, Point) {
        self.bounds_with_tag(self.flag_tag(label_characters))
    }

    /// The flag's tag for a name `label_characters` long, in world units.
    #[must_use]
    pub fn flag_tag(&self, label_characters: usize) -> LayoutRect {
        flag_tag_at(
            self.position,
            self.flag_stem,
            flag_text_size(label_characters),
        )
    }

    /// The crosshair round the dot with `tag`, rounded out to whole units.
    fn bounds_with_tag(&self, tag: LayoutRect) -> (Point, Point) {
        let saturate = |value: f32| value.clamp(i32::MIN as f32, i32::MAX as f32) as i32;
        let span = PROBE_CROSSHAIR_HALF_SPAN;
        (
            Point::new(
                self.position
                    .x
                    .saturating_sub(span)
                    .min(saturate(tag.min.x.floor())),
                self.position
                    .y
                    .saturating_sub(span)
                    .min(saturate(tag.min.y.floor())),
            ),
            Point::new(
                self.position
                    .x
                    .saturating_add(span)
                    .max(saturate(tag.max.x.ceil())),
                self.position
                    .y
                    .saturating_add(span)
                    .max(saturate(tag.max.y.ceil())),
            ),
        )
    }

    /// The crosshair and its reference as drawn, whatever status a run
    /// paints after them: what selection layout and window selection read,
    /// so probes align by what is seen and a snug window takes one.
    #[must_use]
    pub fn layout_bounds(&self) -> (Point, Point) {
        self.drawn_bounds(self.reference.chars().count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_identity_and_optional_binding_fail_closed() {
        assert!(SchematicProbe::new(0, Point::origin(), "P1", None).is_err());
        assert!(SchematicProbe::new(1, Point::origin(), " ", None).is_err());
        assert!(SchematicProbe::new(1, Point::origin(), "V(out)", Some(" ".to_owned())).is_err());
        assert_eq!(
            SchematicProbe::new(1, Point::new(20, 30), "V(out)", Some("V(out)".to_owned()))
                .unwrap()
                .source_expression
                .as_deref(),
            Some("V(out)")
        );
    }

    #[test]
    fn legacy_probe_migrates_enabled_with_plot_intent() {
        let probe = SchematicProbe::new(7, Point::new(20, 30), "V(out)", Some("V(out)".to_owned()))
            .expect("probe");
        let mut wire = serde_json::to_value(probe).expect("serialize");
        let object = wire.as_object_mut().expect("object");
        object.remove("plan_id");
        object.remove("saved_output_id");
        object.remove("enabled");
        object.remove("plot_on_materialization");

        let restored: SchematicProbe = serde_json::from_value(wire).expect("legacy probe");
        assert!(restored.enabled);
        assert!(restored.plot_on_materialization);
        assert!(restored.plan_id.is_none());
        assert!(restored.saved_output_id.is_none());
        assert!(restored.difference_end.is_none(), "a single net's probe");
    }
}
