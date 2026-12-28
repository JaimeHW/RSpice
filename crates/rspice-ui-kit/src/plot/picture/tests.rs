//! A plot keeps the picture it drew while nothing it shows changes; one too
//! costly for a frame is drawn off the frame, and one asked for and then
//! superseded is never shown.

use super::*;
use crate::plot::{Axis, Curves, DecimationWork};
use crate::raster::HeadlessContext as _;

const COLOR: Color32 = Color32::from_rgb(90, 170, 250);

fn sine(samples: usize) -> (Vec<f64>, Vec<f64>) {
    let x: Vec<f64> = (0..samples)
        .map(|index| index as f64 * 10.0 / samples as f64)
        .collect();
    let y = x.iter().map(|x| (x * 3.0).sin()).collect();
    (x, y)
}

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    crate::Theme::default().apply(&ctx);
    ctx
}

/// One frame of a plot `size` big of `curves` copies of a curve over
/// `0..=x1`, each with an identity of its own, and what the cache did for it.
fn frame(
    ctx: &egui::Context,
    cache: &mut DecimationCache,
    curve: (&WaveformValues, &WaveformValues),
    curves: usize,
    x1: f64,
    size: egui::Vec2,
) -> (DecimationWork, Vec<egui::epaint::ClippedShape>) {
    frame_over(ctx, cache, curve, curves, (x1, 1.5), size)
}

/// [`frame`], its Y axis over `-y1..=y1`.
fn frame_over(
    ctx: &egui::Context,
    cache: &mut DecimationCache,
    curve: (&WaveformValues, &WaveformValues),
    curves: usize,
    (x1, y1): (f64, f64),
    size: egui::Vec2,
) -> (DecimationWork, Vec<egui::epaint::ClippedShape>) {
    cache.ensure_version(1);
    let before = cache.work();
    let (x, y) = (
        curve.0.in_memory().unwrap_or_default(),
        curve.1.in_memory().unwrap_or_default(),
    );
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        },
        |ui| {
            let mut spec = PlotSpec::new(
                Axis::linear(0.0, x1, "s"),
                XScale::Linear,
                Axis::linear(-y1, y1, "V"),
            );
            for index in 0..curves {
                spec.traces.push(
                    Trace::new(x, y, COLOR)
                        .cache_key(rspice_results::result_presentation::ResultPart::fixture(
                            index as u64,
                        ))
                        .shared(curve.0, curve.1),
                );
            }
            super::super::render::show(ui, &spec, cache, None, None);
        },
    );
    (cache.work().since(before), output.shapes)
}

fn visit(shape: &Shape, each: &mut impl FnMut(&Shape)) {
    if let Shape::Vec(shapes) = shape {
        for shape in shapes {
            visit(shape, each);
        }
    } else {
        each(shape);
    }
}

/// The strokes of the curves' colour a frame painted.
fn curve_strokes(shapes: &[egui::epaint::ClippedShape]) -> usize {
    let mut strokes = 0;
    for clipped in shapes {
        visit(&clipped.shape, &mut |shape| {
            if let Shape::Path(path) = shape
                && path.stroke.color == egui::epaint::ColorMode::Solid(COLOR)
            {
                strokes += 1;
            }
        });
    }
    strokes
}

/// The images a frame painted from textures of their own.
fn images(shapes: &[egui::epaint::ClippedShape]) -> usize {
    let mut images = 0;
    for clipped in shapes {
        visit(&clipped.shape, &mut |shape| {
            if let Shape::Mesh(mesh) = shape
                && mesh.texture_id != egui::TextureId::default()
            {
                images += 1;
            }
        });
    }
    images
}

/// A stored sweep whose samples cannot be read leaves its plot saying why
/// it is missing, on every frame that shows the plot.
#[test]
fn a_plot_says_why_a_curve_is_missing() {
    struct Lost;
    impl rspice_results::waveform::ColumnSource for Lost {
        fn name(&self) -> &str {
            "V(out)"
        }
        fn store(&self) -> String {
            "run.rsr".to_owned()
        }
        fn rows(&self) -> u64 {
            4
        }
        fn read(&self, _first: u64, _out: &mut [f64]) -> Result<(), String> {
            Err("the disk is gone".to_owned())
        }
    }
    let lost = WaveformValues::stored(
        Arc::new(Lost),
        rspice_results::waveform::StoredWindow {
            first: 0,
            rows: 4,
            lead: rspice_results::waveform::WindowLead::None,
        },
    )
    .expect("the window fits the column");
    let shape = SweepShape::of(&[3.0, 2.0, 1.0, 0.0]);
    let (ctx, mut cache) = (context(), DecimationCache::default());
    for _ in 0..2 {
        cache.ensure_version(1);
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 400.0))),
                ..Default::default()
            },
            |ui| {
                let mut spec = PlotSpec::new(
                    Axis::linear(0.0, 3.0, "s"),
                    XScale::Linear,
                    Axis::linear(-1.0, 1.0, "V"),
                );
                spec.traces.push(
                    Trace::stored(&lost, &lost, COLOR)
                        .cache_key(rspice_results::result_presentation::ResultPart::fixture(1))
                        .shape(&shape),
                );
                super::super::render::show(ui, &spec, &mut cache, None, None);
            },
        );
        let mut said = String::new();
        for clipped in &output.shapes {
            visit(&clipped.shape, &mut |shape| {
                if let Shape::Text(text) = shape
                    && text.galley.text().starts_with("A curve could not be read")
                {
                    said = text.galley.text().to_owned();
                }
            });
        }
        assert!(said.ends_with("the disk is gone."), "{said:?}");
    }
}

fn says_updating(shapes: &[egui::epaint::ClippedShape]) -> bool {
    let mut says = false;
    for clipped in shapes {
        visit(&clipped.shape, &mut |shape| {
            if let Shape::Text(text) = shape {
                says |= text.galley.job.text.starts_with("Updating");
            }
        });
    }
    says
}

#[test]
fn an_unchanged_frame_reads_no_envelope_and_strokes_nothing() {
    let ctx = context();
    let mut cache = DecimationCache::default();
    let (x, y) = sine(5_000);
    let curve = (&WaveformValues::from(x), &WaveformValues::from(y));
    let size = egui::vec2(900.0, 400.0);
    let (first, drawn) = frame(&ctx, &mut cache, curve, 20, 10.0, size);
    assert_eq!(
        (first.rebuilds, first.strokes),
        (20, 20),
        "the first frame reduces and strokes every curve"
    );
    for _ in 0..3 {
        let (again, kept) = frame(&ctx, &mut cache, curve, 20, 10.0, size);
        assert_eq!(
            (again.hits, again.rebuilds, again.strokes),
            (0, 0, 0),
            "an unchanged frame read an envelope or stroked a curve"
        );
        assert_eq!(
            curve_strokes(&kept),
            curve_strokes(&drawn),
            "the kept picture is the one drawn"
        );
    }
    let (zoomed, _) = frame(&ctx, &mut cache, curve, 20, 5.0, size);
    assert_eq!(zoomed.strokes, 20, "a new window draws the picture again");
}

#[test]
fn a_picture_of_more_curve_than_the_plot_has_pixels_is_kept_as_pixels() {
    let ctx = context();
    let mut cache = DecimationCache::default();
    let (x, y) = sine(1_000);
    let curve = (&WaveformValues::from(x), &WaveformValues::from(y));
    // A small plot of a hundred curves holds more points than pixels.
    let size = egui::vec2(240.0, 120.0);
    let (first, drawn) = frame(&ctx, &mut cache, curve, 100, 10.0, size);
    assert_eq!(first.strokes, 100);
    assert_eq!(curve_strokes(&drawn), 0, "no curve is stroked as a shape");
    assert_eq!(images(&drawn), 1, "the curves are one image");
    let (again, kept) = frame(&ctx, &mut cache, curve, 100, 10.0, size);
    assert_eq!((again.hits, again.rebuilds, again.strokes), (0, 0, 0));
    assert_eq!(images(&kept), 1);
}

#[test]
fn a_picture_costing_more_than_a_frame_is_drawn_off_it() {
    let ctx = context();
    let mut cache = DecimationCache::default();
    let (x, y) = sine(40_000);
    let curve = (&WaveformValues::from(x), &WaveformValues::from(y));
    let size = egui::vec2(900.0, 400.0);
    let (asked, shown) = frame(&ctx, &mut cache, curve, 300, 10.0, size);
    assert_eq!(
        (asked.rebuilds, asked.strokes),
        (0, 0),
        "the frame that asks for the picture draws none of it"
    );
    assert!(
        says_updating(&shown),
        "the plot says its curves are updating"
    );
    let started = std::time::Instant::now();
    let arrived = loop {
        let (work, shown) = frame(&ctx, &mut cache, curve, 300, 10.0, size);
        if !says_updating(&shown) {
            break work;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the picture never arrived"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(
        arrived.strokes, 300,
        "the arriving picture holds every curve"
    );
    let (again, _) = frame(&ctx, &mut cache, curve, 300, 10.0, size);
    assert_eq!((again.rebuilds, again.strokes), (0, 0));
}

/// Frames until the picture asked for arrives, and what the cache did on
/// the frame it arrived.
fn arrival(
    ctx: &egui::Context,
    cache: &mut DecimationCache,
    curve: (&WaveformValues, &WaveformValues),
    curves: usize,
    over: (f64, f64),
    size: egui::Vec2,
) -> DecimationWork {
    let started = std::time::Instant::now();
    loop {
        let (work, shown) = frame_over(ctx, cache, curve, curves, over, size);
        if !says_updating(&shown) {
            return work;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the picture never arrived"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The frame a picture drawn off the frame arrives on takes its envelopes
/// in whole, touching none of them, and a later picture of the same curves
/// reads every one of them from the cache.
#[test]
fn an_arriving_picture_keeps_its_envelopes_without_the_frame_touching_each() {
    let ctx = context();
    let mut cache = DecimationCache::default();
    let (x, y) = sine(40_000);
    let curve = (&WaveformValues::from(x), &WaveformValues::from(y));
    let size = egui::vec2(900.0, 400.0);
    let (asked, _) = frame(&ctx, &mut cache, curve, 300, 10.0, size);
    assert_eq!((asked.hits, asked.rebuilds), (0, 0));
    let arrived = arrival(&ctx, &mut cache, curve, 300, (10.0, 1.5), size);
    assert_eq!(
        (arrived.hits, arrived.rebuilds, arrived.strokes),
        (0, 0, 300),
        "the arriving picture's frame took in an envelope by itself"
    );
    // A taller Y axis is a new picture of the same envelopes.
    let (asked, _) = frame_over(&ctx, &mut cache, curve, 300, (10.0, 3.0), size);
    assert_eq!(
        (asked.hits, asked.rebuilds),
        (300, 0),
        "the new picture reads the envelopes the last one kept"
    );
    let arrived = arrival(&ctx, &mut cache, curve, 300, (10.0, 3.0), size);
    assert_eq!((arrived.rebuilds, arrived.strokes), (0, 300));
    // And the picture after it still finds every one of them.
    let (asked, _) = frame_over(&ctx, &mut cache, curve, 300, (10.0, 1.5), size);
    assert_eq!((asked.hits, asked.rebuilds), (300, 0));
}

/// A picture whose envelopes fill the cache's budget is kept: it counts
/// each envelope as the cache counts it, so what it keeps fits, and the next
/// picture of the same curves reads every envelope it kept.
#[test]
fn a_picture_filling_the_budget_is_kept() {
    let (x, y) = sine(40_000);
    let curve = (&WaveformValues::from(x), &WaveformValues::from(y));
    let size = egui::vec2(900.0, 400.0);
    // The points each envelope of this picture holds.
    let ctx = context();
    let mut cache = DecimationCache::default();
    frame(&ctx, &mut cache, curve, 300, 10.0, size);
    arrival(&ctx, &mut cache, curve, 300, (10.0, 1.5), size);
    let points = cache.kept_sets()[0].points()[0];
    // A budget of a hundred envelopes' points alone: a hundred envelopes
    // counted without what keeping each costs filled it, and came to more.
    let ctx = context();
    let mut cache = DecimationCache::with_byte_capacity(100 * points * size_of::<[f64; 2]>());
    frame(&ctx, &mut cache, curve, 300, 10.0, size);
    arrival(&ctx, &mut cache, curve, 300, (10.0, 1.5), size);
    let kept = cache
        .kept_sets()
        .first()
        .map_or(0, |kept| kept.points().len());
    assert!(kept > 0, "the picture filling the budget was let go");
    let (asked, _) = frame_over(&ctx, &mut cache, curve, 300, (10.0, 3.0), size);
    assert_eq!(
        asked.hits, kept as u64,
        "the next picture reads every envelope the last one kept"
    );
}

fn nothing_drawn() -> Built {
    Built {
        drawing: Drawing::Shapes(Vec::new()),
        complete: true,
        unread: None,
        kept: Kept::default(),
        curves: 0,
    }
}

#[test]
fn a_superseded_picture_is_called_off_and_never_shown() {
    let geometry = Geometry {
        plot_rect: Rect::from_min_size(Pos2::ZERO, egui::vec2(100.0, 50.0)),
        pixels_per_point: 1.0,
        x: (0.0, 1.0, XScale::Linear),
        y: (0.0, 1.0, XScale::Linear),
        columns: 128,
        rows: 64,
        background: Color32::BLACK,
    };
    let mut pictures = Pictures::default();
    let (first_cancel, first) = pictures.request(1, geometry);
    let (second_cancel, second) = pictures.request(2, geometry);
    assert!(
        first_cancel.load(Ordering::Relaxed),
        "asking for another picture calls the first off"
    );
    assert!(!second_cancel.load(Ordering::Relaxed));
    *first.lock().expect("the first picture's slot") = Some(nothing_drawn());
    assert!(
        pictures.arrived(2).is_none(),
        "the superseded picture never arrives"
    );
    *second.lock().expect("the second picture's slot") = Some(nothing_drawn());
    let (key, _, _) = pictures
        .arrived(2)
        .expect("the picture asked for last arrives");
    assert_eq!(key, 2);
    assert!(pictures.arrived(2).is_none(), "and arrives once");

    // Return to the current view before the frame consumes an intervening
    // pan. This reuses picture 2 and never submits a new worker request.
    let (cancel, late) = pictures.request(3, geometry);
    *late.lock().unwrap() = Some(nothing_drawn());
    assert!(pictures.arrived(2).is_none());
    assert!(cancel.load(Ordering::Relaxed));
    assert!(pictures.pending.is_none());
    let (cancel, late) = pictures.request(4, geometry);
    assert!(pictures.arrived(2).is_none());
    assert!(cancel.load(Ordering::Relaxed));
    *late.lock().unwrap() = Some(nothing_drawn());
    assert!(pictures.arrived(4).is_none());
}

/// `curves` copies of a curve, each with an identity of its own.
fn copies<'a>(curve: (&'a WaveformValues, &'a WaveformValues), curves: usize) -> Vec<Trace<'a>> {
    let (x, y) = (
        curve.0.in_memory().unwrap_or_default(),
        curve.1.in_memory().unwrap_or_default(),
    );
    (0..curves)
        .map(|index| {
            Trace::new(x, y, COLOR)
                .cache_key(rspice_results::result_presentation::ResultPart::fixture(
                    index as u64,
                ))
                .shared(curve.0, curve.1)
        })
        .collect()
}

/// One frame of a plot of `curves` copies of a curve that it makes only for
/// a new picture, on the frame or off it, counting in `made` the times the
/// frame made them.
fn made_frame(
    ctx: &egui::Context,
    cache: &mut DecimationCache,
    curve: (&WaveformValues, &WaveformValues),
    (curves, size): (usize, egui::Vec2),
    made: &std::cell::Cell<usize>,
) -> (DecimationWork, Vec<egui::epaint::ClippedShape>) {
    cache.ensure_version(1);
    let before = cache.work();
    let owned = (curve.0.clone(), curve.1.clone());
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        },
        |ui| {
            let mut spec = PlotSpec::new(
                Axis::linear(0.0, 10.0, "s"),
                XScale::Linear,
                Axis::linear(-1.5, 1.5, "V"),
            );
            let owned = owned.clone();
            spec.curves = Some(Curves {
                key: 7,
                count: curves,
                make: Box::new(|| {
                    made.set(made.get() + 1);
                    copies(curve, curves)
                }),
                off_frame: Some(Arc::new(move |visit: &mut dyn FnMut(&[Trace<'_>])| {
                    visit(&copies((&owned.0, &owned.1), curves));
                })),
            });
            super::super::render::show(ui, &spec, cache, None, None);
        },
    );
    (cache.work().since(before), output.shapes)
}

/// A picture of more curves than a frame strokes, made where the frame is
/// not, is drawn without any frame making, reading or stroking one of them.
#[test]
fn a_picture_of_more_curves_than_a_frame_strokes_is_made_off_it() {
    let ctx = context();
    let mut cache = DecimationCache::default();
    let (x, y) = sine(4_000);
    let curve = (&WaveformValues::from(x), &WaveformValues::from(y));
    let plot = (500, egui::vec2(900.0, 400.0));
    let made = std::cell::Cell::new(0);
    let (asked, shown) = made_frame(&ctx, &mut cache, curve, plot, &made);
    assert_eq!(
        (made.get(), asked.hits, asked.rebuilds, asked.strokes),
        (0, 0, 0, 0),
        "the frame that asks for the picture makes, reads and strokes none of its curves"
    );
    assert!(
        says_updating(&shown),
        "the plot says its curves are updating"
    );
    let started = std::time::Instant::now();
    let arrived = loop {
        let (work, shown) = made_frame(&ctx, &mut cache, curve, plot, &made);
        if !says_updating(&shown) {
            break work;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the picture never arrived"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(
        arrived.strokes, 500,
        "the arriving picture holds every curve"
    );
    assert_eq!(made.get(), 0, "no frame made a curve");
}

/// Where a frame set the words `label` of a marker's tag.
fn words_at(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<Pos2> {
    let mut at = None;
    for clipped in shapes {
        visit(&clipped.shape, &mut |shape| {
            if let Shape::Text(text) = shape
                && text.galley.text() == label
            {
                at = Some(text.pos);
            }
        });
    }
    at
}

/// A plot over 0..10 by -1.5..1.5 with one marker, and what a frame of it
/// painted.
fn tagged_frame<'a>(
    ctx: &egui::Context,
    cache: &mut DecimationCache,
    marker: (f64, f64),
    curves: impl FnOnce(&mut PlotSpec<'a>),
) -> Vec<egui::epaint::ClippedShape> {
    cache.ensure_version(1);
    let mut spec = PlotSpec::new(
        Axis::linear(0.0, 10.0, "s"),
        XScale::Linear,
        Axis::linear(-1.5, 1.5, "V"),
    );
    spec.markers
        .push(crate::plot::Marker::point(marker.0, marker.1, COLOR, "M1"));
    curves(&mut spec);
    ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 400.0))),
            ..Default::default()
        },
        |ui| {
            super::super::render::show(ui, &spec, cache, None, None);
        },
    )
    .shapes
}

/// A marker's tag keeps clear of a stored curve without a frame that shows
/// the picture it holds making a curve or reading a sample.
#[test]
fn a_held_frame_sets_a_tag_without_reading_a_sample() {
    struct Counted {
        values: Vec<f64>,
        reads: AtomicUsize,
    }
    impl rspice_results::waveform::ColumnSource for Counted {
        fn name(&self) -> &str {
            "V(out)"
        }
        fn store(&self) -> String {
            "run.rsr".to_owned()
        }
        fn rows(&self) -> u64 {
            self.values.len() as u64
        }
        fn read(&self, first: u64, out: &mut [f64]) -> Result<(), String> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            out.copy_from_slice(&self.values[first as usize..][..out.len()]);
            Ok(())
        }
    }
    let (mut x, y) = sine(50_000);
    x.reverse();
    let shape = SweepShape::of(&x);
    let sources = [x, y].map(|values| {
        Arc::new(Counted {
            values,
            reads: AtomicUsize::new(0),
        })
    });
    let stored = sources.each_ref().map(|source| {
        WaveformValues::stored(
            Arc::clone(source) as Arc<dyn rspice_results::waveform::ColumnSource>,
            rspice_results::waveform::StoredWindow {
                first: 0,
                rows: 50_000,
                lead: rspice_results::waveform::WindowLead::None,
            },
        )
        .expect("the window fits the column")
    });
    let made = std::cell::Cell::new(0);
    let (ctx, mut cache) = (context(), DecimationCache::default());
    let mut one_frame = || {
        let shapes = tagged_frame(&ctx, &mut cache, (5.0, 0.0), |spec| {
            spec.curves = Some(Curves {
                key: 7,
                count: 1,
                make: Box::new(|| {
                    made.set(made.get() + 1);
                    vec![
                        Trace::stored(&stored[0], &stored[1], COLOR)
                            .cache_key(rspice_results::result_presentation::ResultPart::fixture(1))
                            .shape(&shape),
                    ]
                }),
                off_frame: None,
            });
        });
        assert!(words_at(&shapes, "M1").is_some(), "the marker is tagged");
        shapes
    };
    let started = std::time::Instant::now();
    while says_updating(&one_frame()) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the picture never arrived"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let read = || {
        sources
            .iter()
            .map(|source| source.reads.load(Ordering::Relaxed))
            .sum::<usize>()
    };
    let before = (made.get(), read());
    assert!(before.1 > 0, "the picture was read from the store");
    for _ in 0..3 {
        one_frame();
    }
    assert_eq!((made.get(), read()), before);
}

/// A tag moves off a curve that runs through it, and then stays where it
/// went until a curve runs through that place too, or a place nearer its
/// point is clear again.
#[test]
fn a_tag_keeps_its_place_while_it_is_clear() {
    // Curves level at each of the values, by the value's own identity.
    const LEVELS: [f64; 4] = [-1.0, 0.12, 1.2, -0.12];
    let ends = LEVELS.map(|level| [level; 2]);
    let (ctx, mut cache) = (context(), DecimationCache::default());
    let mut words = |levels: &[usize]| {
        let shapes = tagged_frame(&ctx, &mut cache, (5.0, 0.0), |spec| {
            spec.traces.extend(levels.iter().map(|&level| {
                Trace::new(&[0.0, 10.0], &ends[level], COLOR).cache_key(
                    rspice_results::result_presentation::ResultPart::fixture(level as u64),
                )
            }));
        });
        words_at(&shapes, "M1").expect("the marker is tagged")
    };
    let usual = words(&[0]);
    // The tag stands about a tenth of the plot over its point.
    let moved = words(&[1]);
    assert_ne!(moved, usual, "a curve ran through the tag");
    assert_eq!(words(&[0]), moved, "its place is still clear");
    assert_eq!(words(&[2]), moved);
    assert_ne!(
        words(&[3]),
        moved,
        "a curve ran through the tag's new place"
    );

    // Curves over and under the point push the tag a line further out; it
    // comes back beside the point once they are gone.
    let far = words(&[1, 3]);
    assert!(
        (far.y - usual.y).abs() > 15.0 && (far.y - moved.y).abs() > 15.0,
        "{far:?} is a line away from {usual:?} and {moved:?}"
    );
    assert_eq!(words(&[0]), usual);
    // Not while an older picture is carried along.
    let places = |settled| super::super::render::tag_places(Some(7), settled);
    assert_eq!(places(false).next(), Some(7));
    assert_eq!(
        places(true).take(7).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 7, 5]
    );
}

/// While a held picture is carried by a pan or a zoom, a place on it meets
/// the curves it met before.
#[test]
fn a_carried_picture_keeps_what_passes_under_a_place() {
    let held = Geometry {
        plot_rect: Rect::from_min_size(pos2(50.0, 20.0), egui::vec2(600.0, 300.0)),
        pixels_per_point: 1.0,
        x: (0.0, 10.0, XScale::Linear),
        y: (0.0, 5.0, XScale::Linear),
        columns: 1024,
        rows: 512,
        background: Color32::BLACK,
    };
    let asked = Geometry {
        x: (1.3, 8.1, XScale::Linear),
        y: (0.4, 5.9, XScale::Linear),
        ..held
    };
    let line = Shape::line_segment(
        [pos2(50.0, 320.0), pos2(650.0, 20.0)],
        Stroke::new(1.0, COLOR),
    );
    let outline = Arc::new(Outline::of_shapes(held.area(), &[line]));
    let carry = held.carry(&asked).expect("both views are linear");
    let (still, carried) = (
        DrawnCurves {
            outline: Arc::clone(&outline),
            carry: None,
        },
        DrawnCurves {
            outline,
            carry: Some(carry),
        },
    );
    let mut met = 0;
    for step in 0_u8..40 {
        let place = Rect::from_min_size(
            pos2(51.0 + 13.0 * f32::from(step), 150.5),
            egui::vec2(60.0, 16.0),
        );
        let moved = Rect::from_two_pos(carry.apply(place.min), carry.apply(place.max));
        assert_eq!(still.pass_under(place), carried.pass_under(moved));
        met += usize::from(still.pass_under(place));
    }
    assert!((1..40).contains(&met), "{met} places met the line");
}
