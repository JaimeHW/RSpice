//! What a drawing canvas does to its view when the canvas changes size.
//!
//! Every drawing editor follows the rule KiCad's canvas follows. The middle
//! of the view stays the middle, so a dock opening under the drawing takes
//! its room from both ends of the view rather than all from one. A view the
//! reader has not zoomed or panned since its last fit is fitted again in the
//! new size, so a drawing framed whole stays whole as the canvas around it
//! changes: the first fit of a document opened before the window has its
//! final layout, and a fitted drawing with a run's plot opening under it.

use egui::{Context, Id, Vec2};

/// A view's zoom and its pan, in the frame its editor keeps them in.
pub type Camera = (f64, (f64, f64));

/// What a canvas that changed size asks of its view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Resize<K> {
    /// The view is as the fit of kind `K` left it: fit it again.
    FitAgain(K),
    /// The reader has zoomed or panned since the last fit, or nothing has
    /// fitted the view: keep the middle of the view where it was. `grew` is
    /// how much the canvas grew on each axis.
    KeepMiddle { grew: Vec2 },
}

/// Notes the canvas's `size` and says what a change since the size last
/// noted asks of `camera`, the view as it stands before this frame's fits
/// and input. `None` when the size did not change by half a point or more.
pub fn canvas_resized<K>(ctx: &Context, id: Id, size: Vec2, camera: Camera) -> Option<Resize<K>>
where
    K: Clone + Send + Sync + 'static,
{
    let size_id = id.with("size");
    let last = ctx.data(|data| data.get_temp::<Vec2>(size_id));
    if last.is_some_and(|last| (last - size).abs().max_elem() < 0.5) {
        return None;
    }
    ctx.data_mut(|data| data.insert_temp(size_id, size));
    let last = last?;
    let fitted = ctx.data(|data| data.get_temp::<(K, Camera)>(id.with("fit")));
    Some(match fitted {
        Some((kind, at)) if same_view(at, camera) => Resize::FitAgain(kind),
        _ => Resize::KeepMiddle { grew: size - last },
    })
}

/// Notes that the view was just fitted by a fit of kind `kind`, and the
/// camera the fit left it at.
pub fn note_fit<K>(ctx: &Context, id: Id, kind: K, camera: Camera)
where
    K: Clone + Send + Sync + 'static,
{
    ctx.data_mut(|data| data.insert_temp(id.with("fit"), (kind, camera)));
}

/// Whether two cameras show the same view, to within the rounding of an
/// editor that keeps its zoom and pan in single precision. A reader's own
/// pan moves the view by a point or more, and a zoom step by a percent.
fn same_view((zoom, (x, y)): Camera, (other_zoom, (other_x, other_y)): Camera) -> bool {
    (zoom - other_zoom).abs() <= zoom.abs() * 1e-5
        && (x - other_x).abs() <= 0.01
        && (y - other_y).abs() <= 0.01
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> Id {
        Id::new("canvas-resize-test")
    }

    #[test]
    fn a_first_size_or_an_unchanged_one_asks_nothing() {
        let ctx = Context::default();
        let camera = (1.0, (0.0, 0.0));
        assert_eq!(
            canvas_resized::<()>(&ctx, id(), Vec2::new(800.0, 600.0), camera),
            None
        );
        assert_eq!(
            canvas_resized::<()>(&ctx, id(), Vec2::new(800.2, 600.0), camera),
            None
        );
    }

    #[test]
    fn a_view_untouched_since_its_fit_is_fitted_again() {
        let ctx = Context::default();
        let fitted = (0.75, (12.0, -40.0));
        let _ = canvas_resized::<u8>(&ctx, id(), Vec2::new(800.0, 600.0), fitted);
        note_fit(&ctx, id(), 2u8, fitted);
        assert_eq!(
            canvas_resized(&ctx, id(), Vec2::new(800.0, 400.0), fitted),
            Some(Resize::FitAgain(2u8))
        );
    }

    #[test]
    fn a_view_the_reader_moved_keeps_its_middle() {
        let ctx = Context::default();
        let fitted = (0.75, (12.0, -40.0));
        let _ = canvas_resized::<u8>(&ctx, id(), Vec2::new(800.0, 600.0), fitted);
        note_fit(&ctx, id(), 2u8, fitted);
        let panned = (0.75, (30.0, -40.0));
        assert_eq!(
            canvas_resized::<u8>(&ctx, id(), Vec2::new(800.0, 400.0), panned),
            Some(Resize::KeepMiddle {
                grew: Vec2::new(0.0, -200.0)
            })
        );
    }

    #[test]
    fn a_slow_drift_is_measured_from_the_size_last_acted_on() {
        let ctx = Context::default();
        let camera = (1.0, (0.0, 0.0));
        let _ = canvas_resized::<()>(&ctx, id(), Vec2::new(800.0, 600.0), camera);
        assert_eq!(
            canvas_resized::<()>(&ctx, id(), Vec2::new(800.0, 600.25), camera),
            None
        );
        assert_eq!(
            canvas_resized::<()>(&ctx, id(), Vec2::new(800.0, 600.75), camera),
            Some(Resize::KeepMiddle {
                grew: Vec2::new(0.0, 0.75)
            })
        );
    }
}
