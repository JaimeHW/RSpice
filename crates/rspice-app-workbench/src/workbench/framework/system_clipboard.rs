//! The platform's clipboard, which every RSpice window and every other
//! program shares.
//!
//! The key that pastes brings the clipboard's text with it. A Paste chosen
//! in a menu or run by another key has none, so the clipboard is asked, and
//! answers after the frame that asked: the desktop as a paste of its own, a
//! browser when it has let the page read, or has refused.

use super::requests::ClipboardImage;
use egui::{Context, Event, Id, Key, Modifiers};

/// What the platform's clipboard holds, as Paste reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardAnswer {
    Text(String),
    /// It is empty, or holds something other than text.
    NoText,
    /// The browser did not let the page read it.
    Refused,
}

/// The platform's clipboard as this window knows it.
#[derive(Debug, Clone, Default)]
pub struct SystemClipboard {
    /// The text this window last put there.
    put: Option<String>,
    /// What the key that pastes brought, for the command it runs.
    pub brought: Option<ClipboardAnswer>,
}

impl SystemClipboard {
    /// Put `text` there, and remember it as this window's.
    pub fn put(&mut self, ctx: &Context, text: String) {
        self.put = Some(text.clone());
        ctx.copy_text(text);
    }

    /// Whether `text` is what this window last put there, so what Copy kept
    /// in the window is what the clipboard holds.
    #[must_use]
    pub fn is_own(&self, text: &str) -> bool {
        self.put.as_deref() == Some(text)
    }
}

/// What the key that pastes brought, where one of `keys` is that key.
#[must_use]
pub fn brought_with(events: &[Event], keys: &[(Key, Modifiers)]) -> Option<ClipboardAnswer> {
    keys.iter()
        .any(|(key, modifiers)| *key == Key::V && modifiers.command)
        .then(|| {
            events
                .iter()
                .find_map(|event| match event {
                    Event::Paste(text) => Some(ClipboardAnswer::Text(text.clone())),
                    _ => None,
                })
                .unwrap_or(ClipboardAnswer::NoText)
        })
}

/// Put a picture there. A large one takes the platform a while to turn into
/// its own formats, so that is done off the window's thread.
#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub fn put_picture(ctx: &Context, picture: ClipboardImage) {
    let ClipboardImage { image, taken } = picture;
    let (ctx, answer) = (ctx.clone(), taken.clone());
    let started = std::thread::Builder::new()
        .name("rspice-clipboard-picture".to_owned())
        .spawn(move || {
            let _ = answer.set(write_picture(&image));
            ctx.request_repaint();
        });
    if let Err(error) = started {
        let _ = taken.set(Err(error.to_string()));
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
fn write_picture(image: &egui::ColorImage) -> Result<(), String> {
    let [width, height] = image.size;
    arboard::Clipboard::new()
        .and_then(|mut clipboard| {
            clipboard.set_image(arboard::ImageData {
                width,
                height,
                bytes: rgba(image).into(),
            })
        })
        .map_err(|error| match error {
            arboard::Error::ClipboardOccupied => {
                "another program is using it. Try again in a moment".to_owned()
            }
            arboard::Error::ClipboardNotSupported => "it takes no pictures here".to_owned(),
            error => error.to_string(),
        })
}

/// Put a picture there. A browser takes one only for a while after a key or a
/// click, and may ask the reader or refuse.
#[cfg(target_arch = "wasm32")]
pub fn put_picture(ctx: &Context, picture: ClipboardImage) {
    let ClipboardImage { image, taken } = picture;
    let png = match png_of(&image) {
        Ok(png) => png,
        Err(error) => {
            let _ = taken.set(Err(error.to_string()));
            return;
        }
    };
    let ctx = ctx.clone();
    rspice_app_services::workbench::browser::clipboard::write_png(&png, move |put| {
        let _ = taken.set(if put {
            Ok(())
        } else {
            Err(
                "the browser refused it, as it does when the picture took long to draw. Try again, or export the drawing to a file"
                    .to_owned(),
            )
        });
        ctx.request_repaint();
    });
}

#[cfg(target_arch = "wasm32")]
fn png_of(image: &egui::ColorImage) -> Result<Vec<u8>, png::EncodingError> {
    let mut bytes = Vec::new();
    let (width, height) = (image.size[0] as u32, image.size[1] as u32);
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgba(image))?;
    writer.finish()?;
    Ok(bytes)
}

/// A picture is drawn on an opaque page, so its pixels are the same with the
/// alpha multiplied in or not.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn rgba(image: &egui::ColorImage) -> Vec<u8> {
    image
        .pixels
        .iter()
        .flat_map(egui::Color32::to_array)
        .collect()
}

/// Put a picture there.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub fn put_picture(ctx: &Context, picture: ClipboardImage) {
    ctx.copy_image(picture.image);
    let _ = picture.taken.set(Ok(()));
}

/// Ask the clipboard for its text. [`answer`] gives it in a later frame.
#[cfg(not(target_arch = "wasm32"))]
pub fn ask(ctx: &Context) {
    let (asked, frame) = (asked_id(ctx), ctx.cumulative_frame_nr());
    ctx.data_mut(|data| data.insert_temp(asked, frame));
    crate::ui::input::request_paste(ctx);
}

/// Ask the clipboard for its text. [`answer`] gives it in a later frame.
#[cfg(target_arch = "wasm32")]
pub fn ask(ctx: &Context) {
    let (asked, ctx) = (asked_id(ctx), ctx.clone());
    rspice_app_services::workbench::browser::clipboard::read_text(move |text| {
        let answer = text.map_or(ClipboardAnswer::Refused, ClipboardAnswer::Text);
        ctx.data_mut(|data| data.insert_temp(asked, answer));
        ctx.request_repaint();
    });
}

/// The answer to [`ask`], once and as soon as it is there. The desktop puts
/// the text among the events of the frame after the one that asked, or puts
/// nothing there when the clipboard holds none.
#[cfg(not(target_arch = "wasm32"))]
pub fn answer(ctx: &Context) -> Option<ClipboardAnswer> {
    let asked = asked_id(ctx);
    let frame = ctx.data(|data| data.get_temp::<u64>(asked))?;
    if ctx.cumulative_frame_nr() <= frame {
        return None;
    }
    ctx.data_mut(|data| data.remove::<u64>(asked));
    Some(ctx.input_mut(|input| {
        let at = input
            .events
            .iter()
            .position(|event| matches!(event, Event::Paste(_)));
        match at.map(|at| input.events.remove(at)) {
            Some(Event::Paste(text)) => ClipboardAnswer::Text(text),
            _ => ClipboardAnswer::NoText,
        }
    }))
}

/// The answer to [`ask`], once and as soon as it is there.
#[cfg(target_arch = "wasm32")]
pub fn answer(ctx: &Context) -> Option<ClipboardAnswer> {
    let asked = asked_id(ctx);
    ctx.data_mut(|data| {
        let answer = data.get_temp::<ClipboardAnswer>(asked);
        data.remove::<ClipboardAnswer>(asked);
        answer
    })
}

/// The window that asked is the one that is answered.
fn asked_id(ctx: &Context) -> Id {
    Id::new("rspice.system-clipboard").with(ctx.viewport_id())
}
