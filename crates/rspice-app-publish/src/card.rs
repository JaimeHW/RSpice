//! The picture that a chat or a forum shows beside the link to the page.

use egui::Color32;
use rspice_publication::format::{Drawing, Ink};

use crate::picture::{self, Look};

const WIDTH: u32 = 1200;
const HEIGHT: u32 = 630;
/// Around the drawing, in pixels.
const RIM: f64 = 36.0;
/// The most pixels a grid step takes: a circuit of three parts does not fill
/// the picture.
const WIDEST_STEP: f64 = 30.0;

/// The sheet as the page shows it on a screen.
const LOOK: Look = Look {
    ground: Color32::from_rgb(0x0d, 0x13, 0x17),
    colour,
    // A line is never thinner than the page draws it.
    thinnest: |_| 1.2,
    smallest_letters: 0.0,
};

/// The sheet as a PNG.
pub(crate) fn draw(sheet: &Drawing) -> Result<Vec<u8>, String> {
    let room = [f64::from(WIDTH) - 2.0 * RIM, f64::from(HEIGHT) - 2.0 * RIM];
    let scale = picture::scale_to_fit(sheet, room, WIDEST_STEP);
    picture::draw(sheet, [WIDTH, HEIGHT], scale, &LOOK)
}

/// The page's colours on a screen.
fn colour(ink: Ink) -> Color32 {
    match ink {
        Ink::Wire | Ink::Bus | Ink::Junction => Color32::from_rgb(0x5a, 0x8a, 0x88),
        Ink::Symbol | Ink::Pin => Color32::from_rgb(0xcb, 0xd2, 0xd7),
        Ink::PartName => Color32::from_rgb(0xe6, 0xe9, 0xeb),
        Ink::PartValue => Color32::from_rgb(0xa3, 0xaa, 0xb0),
        Ink::NetName => Color32::from_rgb(0xdc, 0xb1, 0x55),
        Ink::PinName => Color32::from_rgb(0x93, 0x99, 0x9e),
        Ink::Directive | Ink::Comment => Color32::from_rgb(0x8d, 0x95, 0x9b),
        Ink::Frame => Color32::from_rgb(0x4b, 0x59, 0x63),
    }
}
