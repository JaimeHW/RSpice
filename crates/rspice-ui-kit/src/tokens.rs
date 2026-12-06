//! Design tokens — the single source of truth for the visual system.
//!
//! A [`Tokens`] value bundles the active color [`Palette`] with the metric
//! scales (spacing, type, control sizes, radii) for the reviewed visual
//! identity in one [`Mode`] × [`Density`] combination. The active tokens are installed
//! into the egui [`Context`] by [`crate::theme::Theme::apply`] and read
//! back by widgets via [`Tokens::get`], so every part of the UI renders from
//! the same token set with no per-callsite color or size literals.

use std::sync::Arc;

use egui::{Context, Id};
use serde::{Deserialize, Serialize};

use super::palette::{self, Palette};

// ============================================================================
// Exact mockup spacing scale — identical across modes and densities
// ============================================================================

/// 4 px — tight icon-to-text and chip separation.
pub const SP_2: f32 = 4.0;
/// 6 px — compact control groups.
pub const SP_3: f32 = 6.0;
/// 8 px — default control gap.
pub const SP_4: f32 = 8.0;
/// 12 px — panel inner padding.
pub const SP_5: f32 = 12.0;

// ============================================================================
// Form rhythm
// ============================================================================

/// 6 px — the clear gap between one form control and the next, and between a
/// section header's band and the first control under it: no control touches
/// another or the band over it, and a column of fields, segmented groups and
/// switches stands at one pitch.
pub const FORM_ROW_GAP: f32 = SP_3;

/// 8 px — from a field's edge to its text, typed or chosen: a property
/// field's, a mono input's. Words a page sets in line with a field's text
/// stand this far in from where the field starts. A dialog's rows stand
/// [`crate::widgets::DIALOG_BODY_INSET`] in from its frame.
pub const FIELD_TEXT_INSET: f32 = SP_4;

// ============================================================================
// Type scale (13 px UI base — dense professional tool)
// ============================================================================

/// 10 px — dense table metadata and tertiary annotations.
pub const FS_MICRO: f32 = 10.0;
/// 11 px — metadata, badges, mono annotations.
pub const FS_0: f32 = 11.0;
/// 12 px — secondary UI text, tree rows, inputs.
pub const FS_1: f32 = 12.0;
/// 13 px — base UI text.
pub const FS_2: f32 = 13.0;
/// 14 px — emphasized headings.
pub const FS_3: f32 = 14.0;
/// 16 px — large headings (rare).
pub const FS_4: f32 = 16.0;

// ============================================================================
// Direction / Mode / Density
// ============================================================================

/// Design direction: one coherent visual identity for the whole application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Direction {
    /// "Instrument" — bench-instrument heritage: cool neutral grays, a single
    /// amber accent, mono-forward numerics, 3 px radii, accent line
    /// on the *top* edge of the active tab.
    #[default]
    Instrument,
}

impl Direction {
    /// Control corner radius.
    pub fn radius(self) -> f32 {
        3.0
    }

    /// Large-surface corner radius (menus, cards, popovers).
    pub fn radius_lg(self) -> f32 {
        6.0
    }
}

/// User-selected color-mode policy for the active direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Mode {
    /// Dark surfaces (default for long bench sessions).
    #[default]
    Dark,
    /// Light surfaces.
    Light,
    /// Follow the host operating-system or browser color preference.
    System,
    /// White on black, with no tint or shadow to read past.
    HighContrast,
}

impl Mode {
    /// All modes, in presentation order.
    pub const ALL: [Mode; 4] = [Mode::Dark, Mode::Light, Mode::System, Mode::HighContrast];

    /// Human-readable name.
    pub fn label(self) -> &'static str {
        match self {
            Mode::Dark => "Dark",
            Mode::Light => "Light",
            Mode::System => "System",
            Mode::HighContrast => "High contrast",
        }
    }

    /// Resolve a system-following preference against the current host.
    pub fn effective(self, ctx: &Context) -> Self {
        match self {
            Self::System => match ctx.system_theme() {
                Some(egui::Theme::Light) => Self::Light,
                Some(egui::Theme::Dark) | None => Self::Dark,
            },
            explicit => explicit,
        }
    }
}

/// UI density: compact is the professional default; relaxed enlarges
/// interactive targets without changing the type scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Density {
    /// Compact professional spacing (Instrument: 28 px controls / rows).
    #[default]
    Compact,
    /// Relaxed spacing (Instrument: 32 px controls / 33 px rows).
    Relaxed,
}

impl Density {
    /// All densities, in presentation order.
    #[cfg(test)]
    pub const ALL: [Density; 2] = [Density::Compact, Density::Relaxed];

    /// Human-readable name.
    pub fn label(self) -> &'static str {
        match self {
            Density::Compact => "Compact",
            Density::Relaxed => "Relaxed",
        }
    }
}

// ============================================================================
// Metrics
// ============================================================================

/// Density-dependent control metrics for the reviewed Instrument direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// Height of inputs, selects and buttons.
    pub ctl_h: f32,
    /// Height of list/tree rows.
    pub row_h: f32,
    /// Height of a dense grid's heads and rows under a fine pointer: an ADE
    /// results table's, denser than a list's because a grid is read across.
    pub grid_row_h: f32,
    /// Vertical padding inside bars.
    pub bar_pad: f32,
}

/// Smallest control a coarse pointer can reliably hit.
///
/// `Theme::apply` raises `ctl_h` to at least this when the shell is in touch
/// mode, so a control at or above it is the signal that the composition is
/// laid out for a finger rather than a cursor.
pub const TOUCH_TARGET: f32 = 44.0;

/// The height of a row of a menu or a drop-down list under a fine pointer:
/// every menu's rows, a select's options and a submenu's rows stand at it,
/// one under the next with no gap.
pub const MENU_ROW_HEIGHT: f32 = 24.0;

/// The height a separator takes between two menu rows, its rule centred.
pub const MENU_SEPARATOR_HEIGHT: f32 = 6.0;

impl Metrics {
    /// The height of a menu's or a drop-down list's row: [`MENU_ROW_HEIGHT`]
    /// under a fine pointer, and the control height in a touch composition,
    /// where a row is a finger's target.
    #[must_use]
    pub fn menu_row_height(&self) -> f32 {
        if self.is_touch() {
            self.ctl_h
        } else {
            MENU_ROW_HEIGHT
        }
    }

    /// Whether these metrics describe a touch composition.
    ///
    /// One owner for a threshold that had been spelled out at each widget
    /// that honours it, so a surface cannot honour a different number than
    /// the controls it contains — which is exactly how the Results bars came
    /// to hold 44 px chips inside a 31 px band.
    #[must_use]
    pub fn is_touch(&self) -> bool {
        self.ctl_h >= TOUCH_TARGET
    }

    /// The side a control takes when it is sized for a finger: the theme's
    /// own target in a touch composition, which Accessibility can raise past
    /// [`TOUCH_TARGET`], and never less than that floor elsewhere.
    #[must_use]
    pub fn touch_target(&self) -> f32 {
        self.ctl_h.max(TOUCH_TARGET)
    }

    fn for_selection(_direction: Direction, density: Density) -> Self {
        match density {
            Density::Compact => Metrics {
                ctl_h: 28.0,
                row_h: 28.0,
                grid_row_h: 20.0,
                bar_pad: 6.0,
            },
            Density::Relaxed => Metrics {
                ctl_h: 32.0,
                row_h: 33.0,
                grid_row_h: 24.0,
                bar_pad: 9.0,
            },
        }
    }
}

// ============================================================================
// Tokens
// ============================================================================

/// The resolved token set for the active theme. Cheap to read each frame via
/// [`Tokens::get`] (one `Arc` clone out of egui's context data).
#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    /// Active design direction.
    pub direction: Direction,
    /// Active light/dark mode.
    pub mode: Mode,
    /// Active density.
    pub density: Density,
    /// Whether engineering traces use color, dash, and marker redundancy.
    pub color_safe_traces: bool,
    /// Resolved color palette.
    pub color: Palette,
    /// Density-dependent control metrics.
    pub metrics: Metrics,
    /// Control corner radius.
    pub radius: f32,
    /// Large-surface corner radius.
    pub radius_lg: f32,
}

impl Default for Tokens {
    fn default() -> Self {
        Self::new(Direction::default(), Mode::default(), Density::default())
    }
}

impl Tokens {
    /// Resolve the token set for a theme selection.
    pub fn new(direction: Direction, mode: Mode, density: Density) -> Self {
        let color = match (direction, mode) {
            (Direction::Instrument, Mode::Dark | Mode::System) => palette::INSTRUMENT_DARK,
            (Direction::Instrument, Mode::Light) => palette::INSTRUMENT_LIGHT,
            (Direction::Instrument, Mode::HighContrast) => palette::INSTRUMENT_HIGH_CONTRAST,
        };
        Self {
            direction,
            // What is drawn on this set: a contrast selection paints a dark ground.
            mode: if mode == Mode::HighContrast {
                Mode::Dark
            } else {
                mode
            },
            density,
            color_safe_traces: false,
            color,
            metrics: Metrics::for_selection(direction, density),
            radius: direction.radius(),
            radius_lg: direction.radius_lg(),
        }
    }

    /// The metrics this direction and density give a fine pointer. A touch
    /// composition raises [`Tokens::metrics`] to a finger's target; the
    /// shell's bars and search fields keep these sizes under a finger too.
    #[must_use]
    pub fn pointer_metrics(&self) -> Metrics {
        Metrics::for_selection(self.direction, self.density)
    }

    fn ctx_key() -> Id {
        Id::new("rspice.design.tokens")
    }

    /// Install this token set into the egui context (done by `Theme::apply`).
    /// It belongs to that context alone: a painter reads its palette from
    /// [`Tokens::get`] on its own context, so two contexts in one process
    /// can wear different themes.
    pub fn install(self, ctx: &Context) {
        let tokens = Arc::new(self);
        ctx.data_mut(|d| d.insert_temp(Self::ctx_key(), tokens));
    }

    /// Read the active token set. Falls back to the default theme's tokens if
    /// the theme has not been applied yet (never panics).
    ///
    /// This is the most-called function in the design system (every widget,
    /// every frame), so it takes only the context's read lock; the write
    /// path runs at most once, before the theme is first applied.
    pub fn get(ctx: &Context) -> Arc<Tokens> {
        if let Some(tokens) = ctx.data(|d| d.get_temp::<Arc<Tokens>>(Self::ctx_key())) {
            return tokens;
        }
        ctx.data_mut(|d| {
            d.get_temp_mut_or_insert_with(Self::ctx_key(), || Arc::new(Tokens::default()))
                .clone()
        })
    }

    /// Popover shadow derived from the palette's shadow tokens.
    pub fn shadow(&self) -> egui::epaint::Shadow {
        let (offset_y, blur) = self.color.shadow_geom;
        egui::epaint::Shadow {
            offset: [0, offset_y],
            blur,
            spread: 0,
            color: self.color.shadow_color,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_instrument_direction_deserializes() {
        assert_eq!(
            serde_json::from_str::<Direction>("\"Instrument\"").unwrap(),
            Direction::Instrument
        );
        for retired in ["Meridian", "Graphite", "invented"] {
            assert!(serde_json::from_str::<Direction>(&format!("\"{retired}\"")).is_err());
        }
    }
}
