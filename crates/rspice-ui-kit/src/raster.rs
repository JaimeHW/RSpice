//! Software rasterizer for offscreen renders, so what a surface paints can be
//! asserted about rather than only what it says.
//!
//! Test-only, and deliberately independent of every route the application
//! normally takes to a screen: no GPU, no window, no wasm build, no
//! screenshotting. A caller's pass runs through a headless [`egui::Context`],
//! is tessellated, and is filled here in software, so a render costs nothing
//! but CPU and comes out the same on every machine.
//!
//! # What a render is evidence of
//!
//! Geometry. Column alignment, spacing and rhythm, where a rule falls, whether
//! a row is clipped, whether a surface overflows its viewport.
//!
//! Not wording. [`atlas_coverage`] samples the font atlas nearest-neighbour
//! and unfiltered, so a glyph feature thinner than a texel can still land
//! between two samples — a capital `T` losing its crossbar rasterizes `PVT` as
//! `PVI`. A word read off a render is not a defect report; assert on the
//! galley instead.
//!
//! What a render *is* evidence of about a glyph is whether it has ink, and
//! roughly where. A whole texel row no longer disappears, which it used to:
//! see [`a_glyph_row_one_texel_tall_is_not_dropped`].
//!
//! # PNGs are for people
//!
//! [`Canvas::png`] encodes a render for someone to open. Every test that writes
//! one is `#[ignore]`: an image nobody looks at proves nothing, and writing
//! files is not what the suite is for. Tests that assert stay in the suite and
//! read pixels through [`Canvas::pixels_in`].

use egui::{Color32, Rect, Vec2};

/// A rasterized render, and the colour it was cleared to.
#[derive(Clone)]
pub struct Canvas {
    width: usize,
    height: usize,
    /// What every pixel started as, so "nothing painted here" is a comparison
    /// rather than a guess about which token the caller used.
    background: Color32,
    /// Premultiplied sRGBA, row-major.
    pixels: Vec<Color32>,
    /// Geometry-authentic regression layer. Text is represented by stable
    /// layout boxes rather than glyph texels so runtime identifiers and other
    /// equal-width values cannot make a layout baseline process-random.
    regression_pixels: Vec<Color32>,
}

impl Canvas {
    fn new(width: usize, height: usize, background: Color32) -> Self {
        Self {
            width,
            height,
            background,
            pixels: vec![background; width * height],
            regression_pixels: vec![background; width * height],
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// The pixel at `(x, y)`, premultiplied, or `None` off the canvas.
    pub fn pixel(&self, x: usize, y: usize) -> Option<Color32> {
        (x < self.width && y < self.height).then(|| self.pixels[y * self.width + x])
    }

    pub fn background(&self) -> Color32 {
        self.background
    }

    fn blend(&mut self, x: usize, y: usize, src: [f32; 4]) {
        let index = y * self.width + x;
        blend_pixel(&mut self.pixels[index], src);
        blend_pixel(&mut self.regression_pixels[index], src);
    }

    fn blend_visual_only(&mut self, x: usize, y: usize, src: [f32; 4]) {
        blend_pixel(&mut self.pixels[y * self.width + x], src);
    }

    fn blend_regression_only(&mut self, x: usize, y: usize, src: [f32; 4]) {
        blend_pixel(&mut self.regression_pixels[y * self.width + x], src);
    }

    fn fill_regression_rect(&mut self, rect: Rect, color: Color32) {
        let columns = covered(rect.min.x, rect.max.x, self.width);
        let rows = covered(rect.min.y, rect.max.y, self.height);
        let color = color.to_array().map(f32::from);
        for y in rows {
            for x in columns.clone() {
                self.blend_regression_only(x, y, color);
            }
        }
    }
}

fn blend_pixel(dst: &mut Color32, src: [f32; 4]) {
    let inv = 1.0 - src[3] / 255.0;
    let mut channels = dst.to_array();
    for channel in 0..4 {
        channels[channel] = (src[channel] + f32::from(channels[channel]) * inv)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
    *dst = Color32::from_rgba_premultiplied(channels[0], channels[1], channels[2], channels[3]);
}

impl Canvas {
    /// The last row that anything painted on, so a surface shorter than the
    /// canvas is not reported as acres of empty space.
    pub fn content_height(&self) -> usize {
        (0..self.height)
            .rev()
            .find(|row| {
                self.pixels[row * self.width..(row + 1) * self.width]
                    .iter()
                    .any(|pixel| *pixel != self.background)
            })
            .map_or(0, |row| row + 1)
    }

    /// Every pixel whose centre lies inside `rect`, row-major.
    ///
    /// Clamped to the canvas, and empty when the rect falls outside it — so an
    /// assertion phrased over this iterator must also check that it yielded
    /// something, or a rect placed off-canvas passes it vacuously.
    pub fn pixels_in(&self, rect: Rect) -> impl Iterator<Item = Color32> + '_ {
        let columns = covered(rect.min.x, rect.max.x, self.width);
        let rows = covered(rect.min.y, rect.max.y, self.height);
        rows.flat_map(move |y| {
            columns
                .clone()
                .map(move |x| self.pixels[y * self.width + x])
        })
    }

    /// Stable SHA-256 fingerprint of an approved cropped layout render.
    ///
    /// The domain tag, dimensions, clear colour, and premultiplied sRGBA
    /// geometry pixels are all authenticated. Text glyph texels are replaced
    /// by stable visual-bounds boxes before hashing: the surrounding contract
    /// tests own wording, while this layer owns placement, extent, clipping,
    /// tone, and every non-text pixel. Keeping premultiplied bytes avoids the
    /// lossy straight-alpha conversion used only by [`Self::png`], while the
    /// crop height makes vertical clipping visible even if all surviving
    /// pixels are unchanged.
    pub fn regression_fingerprint(&self, height: usize) -> String {
        use sha2::{Digest as _, Sha256};

        assert!(
            height <= self.height,
            "raster regression crop {height} exceeds canvas height {}",
            self.height
        );
        let mut digest = Sha256::new();
        digest.update(b"rspice-egui-software-layout-raster-v2\0");
        digest.update((self.width as u64).to_le_bytes());
        digest.update((height as u64).to_le_bytes());
        digest.update(self.background.to_array());
        for pixel in &self.regression_pixels[..height * self.width] {
            digest.update(pixel.to_array());
        }
        let digest = digest.finalize();
        format!("{digest:x}")
    }

    /// A PNG with stored (uncompressed) deflate blocks, cropped to `height`
    /// rows. The crate has no image dependency and this is a review artifact,
    /// so size does not matter.
    pub fn png(&self, height: usize) -> Vec<u8> {
        let mut raw = Vec::with_capacity(height * (self.width * 4 + 1));
        for y in 0..height {
            raw.push(0); // filter: none
            for x in 0..self.width {
                let [r, g, b, a] = self.pixels[y * self.width + x].to_array();
                // PNG wants straight alpha; `Color32` is premultiplied.
                let straight = |channel: u8| {
                    if a == 0 {
                        0
                    } else {
                        ((f32::from(channel) * 255.0 / f32::from(a)).round()).clamp(0.0, 255.0)
                            as u8
                    }
                };
                raw.extend_from_slice(&[straight(r), straight(g), straight(b), a]);
            }
        }

        let mut zlib = vec![0x78, 0x01];
        for (index, block) in raw.chunks(65535).enumerate() {
            let last = (index + 1) * 65535 >= raw.len();
            zlib.push(u8::from(last));
            zlib.extend_from_slice(&(block.len() as u16).to_le_bytes());
            zlib.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
            zlib.extend_from_slice(block);
        }
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

        let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut header = Vec::new();
        header.extend_from_slice(&(self.width as u32).to_be_bytes());
        header.extend_from_slice(&(height as u32).to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &header);
        chunk(&mut out, b"IDAT", &zlib);
        chunk(&mut out, b"IEND", &[]);
        out
    }
}

/// The pixel indices along one axis whose centres lie within `min..=max`,
/// clamped to `extent`.
fn covered(min: f32, max: f32, extent: usize) -> std::ops::Range<usize> {
    let first = ((min - 0.5).ceil().max(0.0) as usize).min(extent);
    let last = (max - 0.5).floor();
    let end = if last < 0.0 {
        0
    } else {
        (last as usize).saturating_add(1).min(extent)
    };
    // `max` rather than an assertion: a rect that misses the canvas yields no
    // pixels, which the doc comment above makes the caller's problem.
    first..end.max(first)
}

/// Render `pass` at `size` and rasterize the result.
///
/// `pass` is handed the root [`egui::Ui`] and the colour the canvas was cleared
/// to, so a panel that fills its own background fills it with the same one.
///
/// # Cost
///
/// Three egui passes run: fonts build on the first, sizing settles on the
/// second, and the third is the one rasterized. Each is a full pass over the
/// whole surface followed by a software fill of every triangle it tessellates
/// to, so a render is far from free. Render once and assert over cropped
/// regions with [`Canvas::pixels_in`] rather than rendering once per claim.
pub fn render(size: Vec2, pass: impl FnMut(&mut egui::Ui, Color32)) -> Canvas {
    render_at_pointer(super::Theme::default(), size, None, pass)
}

/// Render `pass` under an explicit theme.
///
/// The default theme is dark, and a surface reviewed only there can be
/// unreadable in light without anyone seeing it: the two palettes do not
/// differ by inversion, and a tone that separates from its background in one
/// can sit on top of it in the other. A review that has to cover both needs
/// the mode as an input rather than a global the renderer assumes.
pub fn render_themed(
    theme: super::Theme,
    size: Vec2,
    pass: impl FnMut(&mut egui::Ui, Color32),
) -> Canvas {
    render_at_pointer(theme, size, None, pass)
}

/// Render `pass` with the pointer parked at `pointer`, so a hover state and
/// any tooltip it opens are part of what gets rasterized.
///
/// The tooltip delay and the still-pointer requirement are cleared: a headless
/// pass has no wall clock for either to elapse against, and a pointer that
/// never moves is as still as one gets.
pub fn render_with_pointer(
    size: Vec2,
    pointer: egui::Pos2,
    pass: impl FnMut(&mut egui::Ui, Color32),
) -> Canvas {
    render_at_pointer(super::Theme::default(), size, Some(pointer), pass)
}

fn render_at_pointer(
    theme: super::Theme,
    size: Vec2,
    pointer: Option<egui::Pos2>,
    mut pass: impl FnMut(&mut egui::Ui, Color32),
) -> Canvas {
    let ctx = egui::Context::default();
    // egui otherwise takes the operating system from the compiling target,
    // and surfaces read it into what they paint (a shortcut keycap says
    // "Cmd K" on macOS and "Ctrl K" elsewhere). A render must come out the
    // same on every machine, so it is always taken on Linux, the host CI
    // checks the reviewed baselines on; Windows paints identically.
    ctx.set_os(egui::os::OperatingSystem::Nix);
    theme.apply(&ctx);
    if pointer.is_some() {
        ctx.all_styles_mut(|style| {
            style.interaction.tooltip_delay = 0.0;
            style.interaction.show_tooltips_only_when_still = false;
        });
    }
    let background = super::tokens::Tokens::get(&ctx).color.bg_app;

    let input = || egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
        events: pointer
            .map(|pointer| vec![egui::Event::PointerMoved(pointer)])
            .unwrap_or_default(),
        ..Default::default()
    };
    let mut run = || ctx.run_headless(input(), |ui| pass(ui, background));
    for _ in 0..2 {
        run();
    }
    rasterize(&ctx, size, &run())
}

/// Run a test frame without a GPU. Keep its texture uploads for software
/// rendering, even when a test inspects only the frame's controls or shapes.
pub trait HeadlessContext {
    fn run_headless(
        &self,
        input: egui::RawInput,
        draw: impl FnMut(&mut egui::Ui),
    ) -> egui::FullOutput;
}

impl HeadlessContext for egui::Context {
    fn run_headless(
        &self,
        input: egui::RawInput,
        draw: impl FnMut(&mut egui::Ui),
    ) -> egui::FullOutput {
        let mut output = self.run_ui(input, draw);
        self.data_mut(|data| {
            data.get_temp_mut_or_default::<Images>(Images::id())
                .apply(&output.textures_delta);
        });
        output.textures_delta.clear();
        output
    }
}

/// The images a context's frames uploaded. A texture freed by this frame
/// remains available for painting it until the next frame starts.
#[derive(Clone, Default)]
struct Images {
    by_id: std::collections::HashMap<egui::TextureId, std::sync::Arc<egui::ColorImage>>,
    free_after_paint: Vec<egui::TextureId>,
}

impl Images {
    fn id() -> egui::Id {
        egui::Id::new("rspice_ui_kit.raster.images")
    }

    fn for_frame(ctx: &egui::Context, output: &egui::FullOutput) -> Self {
        let mut images = ctx
            .data(|data| data.get_temp::<Self>(Self::id()))
            .unwrap_or_default();
        // An integration driving run_ui directly still owns its deltas.
        if !output.textures_delta.is_empty() {
            images.apply(&output.textures_delta);
        }
        images
    }

    fn apply(&mut self, changes: &egui::TexturesDelta) {
        for id in self.free_after_paint.drain(..) {
            self.by_id.remove(&id);
        }
        for (id, deltas) in &changes.set {
            if *id == egui::TextureId::Managed(0) {
                continue;
            }
            for delta in deltas {
                let egui::ImageData::Color(image) = &delta.image;
                let Some([x0, y0]) = delta.pos else {
                    self.by_id.insert(*id, image.clone());
                    continue;
                };
                let Some(whole) = self.by_id.get_mut(id) else {
                    continue;
                };
                let whole = std::sync::Arc::make_mut(whole);
                for y in 0..image.size[1] {
                    for x in 0..image.size[0] {
                        let (tx, ty) = (x0 + x, y0 + y);
                        if tx < whole.size[0] && ty < whole.size[1] {
                            whole.pixels[ty * whole.size[0] + tx] =
                                image.pixels[y * image.size[0] + x];
                        }
                    }
                }
            }
        }
        self.free_after_paint.extend(changes.free.iter().copied());
    }
}

/// Rasterize the last pass of a context the caller drove itself.
///
/// [`render`] runs its passes without input, so a surface that only opens
/// through input (a menu a press opens, a context menu a right-click
/// opens) never reaches it. Drive the context through those frames, then
/// hand its last output here. `ctx` must be the context that produced
/// `output`: the glyphs come from its font atlas.
///
/// `size` is in points. The canvas is `size` times the context's pixels per
/// point, in device pixels, so a context set to 2 renders what a 2x display
/// shows: twice the pixels, with the glyphs from a 2x atlas.
pub fn rasterize(ctx: &egui::Context, size: Vec2, output: &egui::FullOutput) -> Canvas {
    let background = super::tokens::Tokens::get(ctx).color.bg_app;
    let images = Images::for_frame(ctx, output);
    rasterize_onto(ctx, size, background, output, &images)
}

/// One run of text a frame painted, and how far its ink stands off what was
/// painted behind it.
#[derive(Debug, Clone)]
pub struct TextContrast {
    /// The text, as laid out.
    pub text: String,
    /// Where it was laid out, clipped to what was visible, in points.
    pub rect: Rect,
    /// The ink, composited over the ground when it is translucent.
    pub ink: Color32,
    /// The colour most of its box covers with the text taken away.
    pub ground: Color32,
    /// The WCAG contrast ratio of the two.
    pub ratio: f64,
}

/// Every visible run of text in `output` and its contrast against the ground
/// it sits on.
///
/// The ground is measured, not assumed: the frame is rasterized again with
/// its text taken out, and each run's ground is the colour most of its box
/// covers there. A label a theme gives the interface's ink while it sits on
/// the canvas, whose theme is chosen separately, is caught whatever painted
/// that canvas.
pub fn text_contrasts(
    ctx: &egui::Context,
    size: Vec2,
    output: &egui::FullOutput,
) -> Vec<TextContrast> {
    fn strip_text(shape: &egui::Shape) -> egui::Shape {
        match shape {
            egui::Shape::Text(_) => egui::Shape::Noop,
            egui::Shape::Vec(shapes) => egui::Shape::Vec(shapes.iter().map(strip_text).collect()),
            other => other.clone(),
        }
    }
    fn collect<'a>(
        shape: &'a egui::Shape,
        clip: Rect,
        out: &mut Vec<(&'a egui::epaint::TextShape, Rect)>,
    ) {
        match shape {
            egui::Shape::Text(text) => out.push((text, clip)),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, clip, out);
                }
            }
            _ => {}
        }
    }
    let mut bare = output.clone();
    bare.textures_delta.clear();
    for clipped in &mut bare.shapes {
        clipped.shape = strip_text(&clipped.shape);
    }
    let background = super::tokens::Tokens::get(ctx).color.bg_app;
    let images = Images::for_frame(ctx, output);
    let ground = rasterize_onto(ctx, size, background, &bare, &images);
    let pixels_per_point = ctx.pixels_per_point();
    let mut texts = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, clipped.clip_rect, &mut texts);
    }
    let mut contrasts = Vec::new();
    for (text, clip) in texts {
        let rect = Rect::from_min_size(text.pos, text.galley.size())
            .intersect(clip)
            .intersect(Rect::from_min_size(egui::Pos2::ZERO, size));
        let spelled = text.galley.job.text.trim();
        if spelled.is_empty() || rect.width() < 1.0 || rect.height() < 1.0 {
            continue;
        }
        let device = Rect::from_min_max(
            (rect.min.to_vec2() * pixels_per_point).to_pos2(),
            (rect.max.to_vec2() * pixels_per_point).to_pos2(),
        );
        let mut counts: std::collections::HashMap<Color32, usize> =
            std::collections::HashMap::new();
        for pixel in ground.pixels_in(device) {
            *counts.entry(pixel).or_default() += 1;
        }
        let Some((under, _)) = counts
            .into_iter()
            .max_by_key(|(color, count)| (*count, color.to_array()))
        else {
            continue;
        };
        let inks: Vec<Color32> = match text.override_text_color {
            Some(color) => vec![color],
            None => text
                .galley
                .job
                .sections
                .iter()
                .filter(|section| {
                    text.galley
                        .job
                        .text
                        .get(section.byte_range.start.0..section.byte_range.end.0)
                        .is_some_and(|run| run.chars().any(|c| !c.is_whitespace()))
                })
                .map(|section| match section.format.color {
                    Color32::PLACEHOLDER => text.fallback_color,
                    color => color,
                })
                .collect(),
        };
        for ink in inks {
            let ink = ink.gamma_multiply(text.opacity_factor);
            let ink = composite(ink, under);
            contrasts.push(TextContrast {
                text: spelled.to_owned(),
                rect,
                ink,
                ground: under,
                ratio: super::palette::contrast_ratio(ink, under),
            });
        }
    }
    contrasts
}

/// `ink` (premultiplied) laid over the opaque `ground`.
fn composite(ink: Color32, ground: Color32) -> Color32 {
    let keep = 1.0 - f32::from(ink.a()) / 255.0;
    let channel = |ink: u8, ground: u8| {
        (f32::from(ink) + f32::from(ground) * keep)
            .round()
            .min(255.0) as u8
    };
    Color32::from_rgb(
        channel(ink.r(), ground.r()),
        channel(ink.g(), ground.g()),
        channel(ink.b(), ground.b()),
    )
}

/// The input of a display `size` points across at `pixels_per_point`, the way
/// a real 2x display reports itself (its native scale, not a zoom), for a
/// caller that drives its own context into [`rasterize`].
pub fn display_input(size: Vec2, pixels_per_point: f32) -> egui::RawInput {
    let mut input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };
    input
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = Some(pixels_per_point);
    input
}

fn rasterize_onto(
    ctx: &egui::Context,
    size: Vec2,
    background: Color32,
    output: &egui::FullOutput,
    images: &Images,
) -> Canvas {
    let atlas = ctx.fonts(|fonts| fonts.image());
    let pixels_per_point = ctx.pixels_per_point();
    let primitives = ctx.tessellate(output.shapes.clone(), pixels_per_point);

    let device = size * pixels_per_point;
    let mut canvas = Canvas::new(device.x as usize, device.y as usize, background);
    // The tessellator works in points; the canvas is device pixels.
    let to_device = |point: egui::Pos2| (point.to_vec2() * pixels_per_point).to_pos2();
    for primitive in &primitives {
        let egui::epaint::Primitive::Mesh(mesh) = &primitive.primitive else {
            continue;
        };
        // A mesh drawn with an uploaded image is filled from that image. One
        // whose upload this render never saw (a caller-driven context hands
        // over only its last frame) is left unfilled: the font atlas is never
        // the right picture of it.
        let image = images.by_id.get(&mesh.texture_id).map(AsRef::as_ref);
        if mesh.texture_id != egui::TextureId::Managed(0) && image.is_none() {
            continue;
        }
        let clip = Rect::from_min_max(
            to_device(primitive.clip_rect.min),
            to_device(primitive.clip_rect.max),
        );
        for triangle in mesh.indices.chunks_exact(3) {
            let vertices = [
                mesh.vertices[triangle[0] as usize],
                mesh.vertices[triangle[1] as usize],
                mesh.vertices[triangle[2] as usize],
            ]
            .map(|vertex| egui::epaint::Vertex {
                pos: to_device(vertex.pos),
                ..vertex
            });
            let glyph_triangle = mesh.texture_id == egui::TextureId::Managed(0)
                && vertices
                    .iter()
                    .any(|vertex| vertex.uv != egui::epaint::WHITE_UV);
            fill_triangle(&mut canvas, &atlas, image, &vertices, clip, glyph_triangle);
        }
    }
    // Glyph texture coordinates encode the exact characters and therefore
    // include legitimate process-random values such as freshly minted UUIDs.
    // Reintroduce text into the regression layer as its laid-out visual box:
    // position, extent, clipping, opacity and tone remain authenticated while
    // the spelling continues to be owned by the galley contract tests.
    for shape in &output.shapes {
        paint_text_regression_shape(&mut canvas, &shape.shape, shape.clip_rect, pixels_per_point);
    }
    canvas
}

fn paint_text_regression_shape(
    canvas: &mut Canvas,
    shape: &egui::Shape,
    clip: Rect,
    pixels_per_point: f32,
) {
    match shape {
        egui::Shape::Vec(shapes) => {
            for shape in shapes {
                paint_text_regression_shape(canvas, shape, clip, pixels_per_point);
            }
        }
        egui::Shape::Text(text) => {
            let color = text.override_text_color.unwrap_or_else(|| {
                text.galley
                    .job
                    .sections
                    .iter()
                    .map(|section| section.format.color)
                    .find(|color| *color != Color32::PLACEHOLDER)
                    .unwrap_or(text.fallback_color)
            });
            let color = color.gamma_multiply(text.opacity_factor);
            // `visual_bounding_rect` follows the tight glyph mesh, so changing
            // one equal-advance monospace character changes it. The galley's
            // layout rectangle is the contract the surrounding UI actually
            // reserves and remains stable for equal-width runtime values.
            let layout_rect = Rect::from_min_size(text.pos, text.galley.size()).intersect(clip);
            canvas.fill_regression_rect(
                Rect::from_min_max(
                    (layout_rect.min.to_vec2() * pixels_per_point).to_pos2(),
                    (layout_rect.max.to_vec2() * pixels_per_point).to_pos2(),
                ),
                color,
            );
        }
        _ => {}
    }
}

fn fill_triangle(
    canvas: &mut Canvas,
    atlas: &egui::ColorImage,
    image: Option<&egui::ColorImage>,
    vertices: &[egui::epaint::Vertex; 3],
    clip: Rect,
    glyph_triangle: bool,
) {
    let positions = vertices.map(|vertex| vertex.pos);
    let min_x = positions
        .iter()
        .fold(f32::MAX, |acc, p| acc.min(p.x))
        .max(clip.min.x)
        .max(0.0)
        .floor() as usize;
    let max_x = (positions
        .iter()
        .fold(f32::MIN, |acc, p| acc.max(p.x))
        .min(clip.max.x)
        .min(canvas.width as f32 - 1.0)
        .ceil()) as isize;
    let min_y = positions
        .iter()
        .fold(f32::MAX, |acc, p| acc.min(p.y))
        .max(clip.min.y)
        .max(0.0)
        .floor() as usize;
    let max_y = (positions
        .iter()
        .fold(f32::MIN, |acc, p| acc.max(p.y))
        .min(clip.max.y)
        .min(canvas.height as f32 - 1.0)
        .ceil()) as isize;
    if max_x < min_x as isize || max_y < min_y as isize {
        return;
    }

    let area = edge(positions[0], positions[1], positions[2]);
    if area.abs() < f32::EPSILON {
        return;
    }
    // What a person sees fills a pixel centre on an edge only when that edge
    // is a top or a left one, as a GPU's fill rule has it, so two triangles
    // sharing the edge fill it once between them. Filled by both, a
    // translucent fill drew its triangles' seam as a darker line that no
    // screen shows: a modal's scrim, split corner to corner, crossed a square
    // render with a diagonal. The regression channel keeps filling the centre
    // from both sides, so every reviewed baseline still authenticates the
    // render it was approved on; moving it to the same rule is a re-baselining
    // of its own.
    let owns_edge = [(1, 2), (2, 0), (0, 1)]
        .map(|(from, to)| top_left_edge(positions[from], positions[to], area.is_sign_positive()));

    for y in min_y..=(max_y as usize) {
        for x in min_x..=(max_x as usize) {
            let point = egui::pos2(x as f32 + 0.5, y as f32 + 0.5);
            // A pixel is drawn only where its centre lies inside the clip, as
            // a GPU's scissor has it. The bounds above round outwards, and a
            // picture laid a point past its pane's edge was drawn over the
            // hairline beside the pane, which no screen shows.
            if point.x < clip.min.x
                || point.x >= clip.max.x
                || point.y < clip.min.y
                || point.y >= clip.max.y
            {
                continue;
            }
            let w0 = edge(positions[1], positions[2], point) / area;
            let w1 = edge(positions[2], positions[0], point) / area;
            let w2 = edge(positions[0], positions[1], point) / area;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let seen = [w0, w1, w2]
                .into_iter()
                .zip(owns_edge)
                .all(|(weight, owned)| weight > 0.0 || owned);
            let weights = [w0, w1, w2];
            let mut color = [0.0f32; 4];
            let mut uv = egui::Vec2::ZERO;
            for (vertex, weight) in vertices.iter().zip(weights) {
                let channels = vertex.color.to_array();
                for channel in 0..4 {
                    color[channel] += f32::from(channels[channel]) * weight;
                }
                uv += vertex.uv.to_vec2() * weight;
            }
            // Geometry is untextured, glyph coverage from the font atlas, or
            // an image the frame uploaded; icons are vector strokes, which
            // arrive as geometry.
            if let Some(image) = image {
                let texel = image_texel(image, uv).to_array();
                for channel in 0..4 {
                    color[channel] *= f32::from(texel[channel]) / 255.0;
                }
            } else {
                let coverage = atlas_coverage(atlas, uv);
                for channel in &mut color {
                    *channel *= coverage;
                }
            }
            if color[3] <= 0.5 {
                continue;
            }
            match (glyph_triangle, seen) {
                (true, true) => canvas.blend_visual_only(x, y, color),
                (true, false) => {}
                (false, true) => canvas.blend(x, y, color),
                (false, false) => canvas.blend_regression_only(x, y, color),
            }
        }
    }
}

fn edge(a: egui::Pos2, b: egui::Pos2, c: egui::Pos2) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

/// Whether the edge `from`→`to` of a triangle is a left edge, whose inside
/// lies towards +x, or a top edge, level with its inside below it (+y on
/// screen). `positive` is the sign of the triangle's area, which says on
/// which side of the edge its inside lies.
fn top_left_edge(from: egui::Pos2, to: egui::Pos2, positive: bool) -> bool {
    // The gradient of `edge(from, to, p)` in p, turned to point inside.
    let sign = if positive { 1.0 } else { -1.0 };
    let inward_x = -(to.y - from.y) * sign;
    let inward_y = (to.x - from.x) * sign;
    inward_x > 0.0 || (inward_x == 0.0 && inward_y > 0.0)
}

/// Glyph alpha at a normalized atlas coordinate.
///
/// The tessellator points untextured geometry at the atlas's reserved white
/// pixel, so sampling unconditionally is correct for both cases.
///
/// The texel a coordinate lies in is `floor(uv * size)`. This rounded instead,
/// which is `floor(uv * size + 0.5)` — a half-texel bias, and for a glyph laid
/// out at its natural size that is a whole texel: every pixel centre sampled
/// the row *below* the one it covers. A feature taller than the shift survived
/// it; a one-texel feature did not. `=` rasterized as a single bar and `-`
/// vanished outright, at every size the surfaces use.
fn atlas_coverage(atlas: &egui::ColorImage, uv: egui::Vec2) -> f32 {
    let [width, height] = atlas.size;
    if width == 0 || height == 0 {
        return 1.0;
    }
    let x = ((uv.x * width as f32).floor() as isize).clamp(0, width as isize - 1) as usize;
    let y = ((uv.y * height as f32).floor() as isize).clamp(0, height as isize - 1) as usize;
    f32::from(atlas.pixels[y * width + x].a()) / 255.0
}

/// The texel of an uploaded image under `uv`, nearest-neighbour.
fn image_texel(image: &egui::ColorImage, uv: egui::Vec2) -> Color32 {
    let [width, height] = image.size;
    if width == 0 || height == 0 {
        return Color32::TRANSPARENT;
    }
    let x = ((uv.x * width as f32).floor() as isize).clamp(0, width as isize - 1) as usize;
    let y = ((uv.y * height as f32).floor() as isize).clamp(0, height as isize - 1) as usize;
    image.pixels[y * width + x]
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in bytes {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// The chain every render-based assertion in the crate rests on: a rect painted
/// at a position lands at that position, in the colour it was painted, and
/// nowhere else.
///
/// Without this, a break anywhere between the caller's closure and the pixels —
/// a lost pass, a clip rect, an off-by-one in the fill — reads as a layout
/// defect in whatever surface was being rendered.
#[test]
fn a_painted_rect_covers_its_own_pixels_and_nothing_else() {
    let painted = Rect::from_min_size(egui::pos2(24.0, 18.0), egui::vec2(40.0, 26.0));
    let ink = Color32::from_rgb(220, 40, 120);
    let canvas = render(egui::vec2(120.0, 80.0), |ui, background| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(background))
            .show(ui, |ui| ui.painter().rect_filled(painted, 0.0, ink));
    });

    // Inset past the tessellator's one-pixel feathering, which blends the
    // outermost row of the rect with what is behind it.
    let region = painted.shrink(2.0);
    let inside: Vec<Color32> = canvas.pixels_in(region).collect();
    // The region's bounds are whole pixels, so it covers exactly its area.
    assert_eq!(
        inside.len(),
        (region.width() * region.height()) as usize,
        "pixels_in covered {} pixels of a {}x{} region",
        inside.len(),
        region.width(),
        region.height()
    );
    assert!(
        inside.iter().all(|pixel| *pixel != canvas.background()),
        "the painted rect left background pixels inside itself"
    );
    assert!(
        inside.iter().all(|pixel| *pixel == ink),
        "the painted rect is not the colour it was painted"
    );

    let below = Rect::from_min_max(
        egui::pos2(0.0, painted.max.y + 2.0),
        egui::pos2(120.0, 80.0),
    );
    let outside: Vec<Color32> = canvas.pixels_in(below).collect();
    assert!(!outside.is_empty(), "no pixels below the painted rect");
    assert!(
        outside.iter().all(|pixel| *pixel == canvas.background()),
        "something painted below the rect"
    );
}

/// An image a surface uploads is what fills the mesh drawn with it. Filled from
/// the font atlas instead, a density plot rendered as a block of white glyph
/// hash, and the render read as a broken eye diagram.
#[test]
fn an_uploaded_image_fills_its_mesh_from_its_own_texels() {
    let painted = Rect::from_min_size(egui::pos2(20.0, 16.0), egui::vec2(64.0, 32.0));
    let top = Color32::from_rgb(40, 200, 90);
    let bottom = Color32::from_rgba_unmultiplied(220, 40, 120, 128);
    let mut texture: Option<egui::TextureHandle> = None;
    let canvas = render(egui::vec2(120.0, 80.0), |ui, background| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(background))
            .show(ui, |ui| {
                let handle = texture.get_or_insert_with(|| {
                    let image = egui::ColorImage::new([2, 2], vec![top, top, bottom, bottom]);
                    ui.ctx()
                        .load_texture("raster.test", image, egui::TextureOptions::NEAREST)
                });
                ui.painter().image(
                    handle.id(),
                    painted,
                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            });
    });

    let upper = Rect::from_min_max(
        painted.min + egui::vec2(2.0, 2.0),
        painted.center() - egui::vec2(0.0, 2.0),
    );
    assert!(
        canvas.pixels_in(upper).all(|pixel| pixel == top),
        "the image's top row is not what fills the top of its rect"
    );
    let lower = Rect::from_min_max(
        painted.center() + egui::vec2(0.0, 2.0),
        painted.max - egui::vec2(2.0, 2.0),
    );
    let expected = {
        let mut ground = canvas.background();
        blend_pixel(&mut ground, bottom.to_array().map(f32::from));
        ground
    };
    assert!(
        canvas.pixels_in(lower).all(|pixel| pixel == expected),
        "the image's translucent bottom row is not composited over the ground"
    );
}

#[test]
fn partial_uploads_apply_in_order_before_a_texture_is_freed() {
    let ctx = egui::Context::default();
    let options = egui::TextureOptions::NEAREST;
    let mut texture = ctx.load_texture(
        "two pixels",
        egui::ColorImage::filled([2, 1], Color32::BLACK),
        options,
    );
    let id = texture.id();
    let first = ctx.run_headless(egui::RawInput::default(), |_| {});
    assert!(first.textures_delta.is_empty());
    texture.set_partial(
        [0, 0],
        egui::ColorImage::filled([1, 1], Color32::RED),
        options,
    );
    texture.set_partial(
        [1, 0],
        egui::ColorImage::filled([1, 1], Color32::GREEN),
        options,
    );
    texture.set_partial(
        [0, 0],
        egui::ColorImage::filled([1, 1], Color32::BLUE),
        options,
    );
    drop(texture);
    let last = ctx.run_headless(egui::RawInput::default(), |_| {});
    assert!(last.textures_delta.is_empty());
    let images = Images::for_frame(&ctx, &last);
    assert_eq!(images.by_id[&id].pixels, [Color32::BLUE, Color32::GREEN]);
    let next = ctx.run_headless(egui::RawInput::default(), |_| {});
    assert!(!Images::for_frame(&ctx, &next).by_id.contains_key(&id));
}

/// A surface that paints the host's own vocabulary — a shortcut keycap reads
/// "Cmd K" on macOS — would otherwise fingerprint differently per machine.
#[test]
fn every_render_is_taken_on_the_same_host() {
    let mut hosts = Vec::new();
    let size = egui::vec2(8.0, 8.0);
    let _ = render(size, |ui, _| hosts.push(ui.ctx().os()));
    let _ = render_with_pointer(size, egui::pos2(1.0, 1.0), |ui, _| {
        hosts.push(ui.ctx().os());
    });
    assert!(!hosts.is_empty());
    assert!(
        hosts
            .iter()
            .all(|host| *host == egui::os::OperatingSystem::Nix),
        "{hosts:?}"
    );
}

/// Which rows of a rasterized `text` carry ink, at the mono size a surface
/// would paint it at.
pub fn glyph_ink_rows(text: &str, size: f32) -> Vec<usize> {
    const CANVAS: egui::Vec2 = egui::vec2(40.0, 30.0);
    let canvas = render(CANVAS, |ui, background| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(background))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(text)
                        .font(super::theme::mono(size, super::theme::FontWeight::Regular))
                        .color(Color32::WHITE),
                );
            });
    });
    (0..CANVAS.y as usize)
        .filter(|y| {
            canvas
                .pixels_in(Rect::from_min_size(
                    egui::pos2(0.0, *y as f32),
                    egui::vec2(CANVAS.x, 1.0),
                ))
                .any(|pixel| pixel != canvas.background())
        })
        .collect()
}

/// A glyph feature one texel tall survives the sampler.
///
/// The atlas is sampled nearest-neighbour, which is a deliberate choice — a
/// filtered sample would report ink where a surface painted none. But the
/// sample was taken with `round`, which is `floor(t + 0.5)`: a half-texel bias
/// that, for a glyph laid out at its natural size, is a whole texel. Every
/// pixel centre read the atlas row below the one it covered.
///
/// Anything thicker than the shift survived it, so the harness looked right.
/// A one-texel feature did not: `=` rasterized as a single bar at every size
/// these surfaces use, and `-` disappeared outright. Both are the shapes a
/// render-based assertion about a table, a units column or an axis label is
/// most likely to be asking about.
///
/// The equals sign is the case worth pinning, because the failure was silent
/// in exactly the way a missing row is: it still painted *something*.
#[test]
fn a_glyph_row_one_texel_tall_is_not_dropped() {
    for size in [super::tokens::FS_0, super::tokens::FS_2] {
        let equals = glyph_ink_rows("=", size);
        assert!(
            equals.len() >= 2,
            "`=` is two bars and rasterized as {} row(s) at {size}: {equals:?}",
            equals.len()
        );
        let (first, last) = (equals[0], equals[equals.len() - 1]);
        assert!(
            last - first >= 2,
            "`=` rasterized as one thick bar rather than two at {size}: {equals:?}"
        );
        assert!(
            (first..=last).any(|row| !equals.contains(&row)),
            "`=` has no gap between its bars at {size}: {equals:?}"
        );

        // The other one-texel shape, which vanished completely rather than
        // being halved — the failure a count of bars would not have caught.
        assert!(
            !glyph_ink_rows("-", size).is_empty(),
            "`-` rasterized as nothing at {size}"
        );
    }
}
