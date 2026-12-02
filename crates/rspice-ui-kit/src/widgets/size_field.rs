//! A size field: a number typed into a well, then a small menu of the
//! binary unit it is in.
//!
//! Every size a person types goes through here, so each one reads, parses
//! and refuses the same way. The unit is a choice rather than part of the
//! text, so a reader changes 10 GiB to 10 MiB with one pick, and a typed
//! suffix ("10G", "500 MiB") is read and moved into the menu.
//!
//! The menu offers binary units alone. A "GB" beside "GiB" would make a typed
//! "10 GB" read back as 9.313 GiB, so a decimal suffix typed by habit is read
//! as the binary unit the menu then shows.

use egui::{Align, Context, Id, Layout, Response, Stroke, TextEdit, Ui, vec2};

use crate::theme;
use crate::tokens::{self, Tokens};

/// Air between the number's well and its unit's menu: they read as one
/// pair, never as one control.
const UNIT_GAP: f32 = 4.0;

/// A binary unit a size is stated in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SizeUnit {
    KiB,
    MiB,
    GiB,
    TiB,
}

impl SizeUnit {
    /// Smallest first, as the menu lists them.
    pub const ALL: [Self; 4] = [Self::KiB, Self::MiB, Self::GiB, Self::TiB];

    /// The bytes one of this unit holds.
    #[must_use]
    pub const fn bytes(self) -> u64 {
        match self {
            Self::KiB => 1 << 10,
            Self::MiB => 1 << 20,
            Self::GiB => 1 << 30,
            Self::TiB => 1 << 40,
        }
    }

    /// What the menu calls it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::KiB => "KiB",
            Self::MiB => "MiB",
            Self::GiB => "GiB",
            Self::TiB => "TiB",
        }
    }

    /// The unit `bytes` reads in: the largest that states it as a whole
    /// number, so 1536 MiB stays 1536 MiB and 10240 MiB reads 10 GiB; failing
    /// that, the largest it holds at least one of. Nothing reads in GiB.
    #[must_use]
    pub fn fitting(bytes: u64) -> Self {
        if bytes == 0 {
            return Self::GiB;
        }
        let largest = Self::ALL.into_iter().rev();
        largest
            .clone()
            .find(|unit| bytes.is_multiple_of(unit.bytes()))
            .or_else(|| largest.clone().find(|unit| bytes >= unit.bytes()))
            .unwrap_or(Self::KiB)
    }

    /// The unit a suffix typed after a number names, in any case: K, KB or
    /// KiB, and so on up to T.
    fn from_suffix(suffix: &str) -> Option<Self> {
        let suffix = suffix.to_ascii_lowercase();
        let unit = match suffix.as_bytes().first()? {
            b'k' => Self::KiB,
            b'm' => Self::MiB,
            b'g' => Self::GiB,
            b't' => Self::TiB,
            _ => return None,
        };
        matches!(&suffix[1..], "" | "b" | "ib").then_some(unit)
    }

    /// The largest unit `bytes` holds at least one of: the one a bound is
    /// stated in, where a whole number of a small unit would run long.
    fn largest_within(bytes: u64) -> Self {
        Self::ALL
            .into_iter()
            .rev()
            .find(|unit| bytes >= unit.bytes())
            .unwrap_or(Self::KiB)
    }
}

/// What a size field's text says: its number, and the unit a suffix typed
/// after it names. `None` when it is not a size: no number, a negative one,
/// or a suffix that names no unit.
#[must_use]
pub fn parse_size(text: &str) -> Option<(f64, Option<SizeUnit>)> {
    let text = text.trim();
    let number = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &text[number.len()..];
    let unit = if suffix.is_empty() {
        None
    } else {
        Some(SizeUnit::from_suffix(suffix)?)
    };
    let number: f64 = number.trim().replace([',', '_'], "").parse().ok()?;
    (number.is_finite() && number >= 0.0).then_some((number, unit))
}

/// `bytes` as the number a field shows in `unit`: whole as it is, otherwise
/// to four significant digits with no trailing zeros.
#[must_use]
pub fn size_number(bytes: u64, unit: SizeUnit) -> String {
    if bytes.is_multiple_of(unit.bytes()) {
        return (bytes / unit.bytes()).to_string();
    }
    let value = bytes as f64 / unit.bytes() as f64;
    let decimals = match value {
        value if value < 10.0 => 3,
        value if value < 100.0 => 2,
        value if value < 1000.0 => 1,
        _ => 0,
    };
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// What a size field reports when a reader leaves it changed, or picks
/// another unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeEdit {
    /// The size it now holds, in bytes.
    Set(u64),
    /// It was emptied, so it follows what stands in it again.
    Cleared,
}

/// One frame of a [`SizeField`].
pub struct SizeFieldOutput {
    /// What the reader changed this frame.
    pub edit: Option<SizeEdit>,
    /// Why the field will not take what it holds, while it holds that: the
    /// sentence its row states where it describes the setting.
    pub refusal: Option<String>,
    /// The number's well.
    pub response: Response,
}

/// What a typed text reads as in a field.
#[derive(Debug, PartialEq)]
enum Reading {
    /// A size, and the unit it was typed in.
    Size(u64, SizeUnit),
    /// Nothing, in a field that may be left empty.
    Empty,
    /// Not a size the field takes, and why.
    Refused(String),
}

/// What a field keeps between frames: a reader's draft, the unit picked, and
/// a refused text with its reason.
#[derive(Clone, Default)]
struct Held {
    /// What is typed while the field has the keyboard.
    draft: Option<String>,
    /// The unit the menu shows, and the size it was chosen for.
    unit: Option<(Option<u64>, SizeUnit)>,
    /// A text the field would not take, while the size it was typed over
    /// stands.
    refused: Option<Refused>,
    /// A press brought the keyboard, and has not been released.
    pressing: bool,
}

#[derive(Clone)]
struct Refused {
    value: Option<u64>,
    text: String,
    why: String,
}

fn held_id(id: Id) -> Id {
    id.with("rspice.size_field")
}

/// A size typed as a number, its unit picked from a small menu after it.
///
/// The pair is `width` wide: the menu as wide as its longest unit, the well
/// the rest. On first showing a size reads in [`SizeUnit::fitting`]; a unit
/// picked or typed holds for as long as the size it was chosen for. Picking
/// another unit keeps the number and moves it to that unit; in an empty
/// field it restates what the field follows in that unit, and the field
/// still follows it: only a typed number gives it a size of its own. Text
/// that is not a size the field takes stays in the well, marked in the
/// error tone, with its reason in [`SizeFieldOutput::refusal`], until it is
/// mended or Escape returns the field to its size.
#[must_use = "a size field does nothing until it is shown"]
pub struct SizeField<'a> {
    id: Id,
    label: &'a str,
    value: Option<u64>,
    stand_in: Option<(Option<u64>, &'a str)>,
    least: u64,
    most: u64,
    granule: u64,
    figure: bool,
}

impl<'a> SizeField<'a> {
    /// A field named `label` holding `value` bytes; `None` is empty.
    pub fn new(id: Id, label: &'a str, value: Option<u64>) -> Self {
        Self {
            id,
            label,
            value,
            stand_in: None,
            least: 0,
            most: u64::MAX,
            granule: 1,
            figure: false,
        }
    }

    /// Let the field be emptied. While it is, `stand_in` stands in it faint:
    /// the size it then follows, or `none` when there is no such size.
    pub fn may_be_empty(mut self, stand_in: Option<u64>, none: &'a str) -> Self {
        self.stand_in = Some((stand_in, none));
        self
    }

    /// The sizes it takes, from `least` to `most` bytes.
    pub fn range(mut self, least: u64, most: u64) -> Self {
        self.least = least;
        self.most = most.max(least);
        self
    }

    /// Round a typed size to whole `bytes`, the grain the setting is held
    /// in, so what the field shows is what was kept.
    pub fn granule(mut self, bytes: u64) -> Self {
        self.granule = bytes.max(1);
        self
    }

    /// Draw the number as a dragged figure is: centred, in the widget fill
    /// and the dim tone, for a column of figures it stands among.
    pub fn figure(mut self) -> Self {
        self.figure = true;
        self
    }

    /// Why the field `id` will not take what it holds over `value`, if it
    /// will not: for a row that states it before the field is drawn.
    #[must_use]
    pub fn refusal(ctx: &Context, id: Id, value: Option<u64>) -> Option<String> {
        ctx.data(|data| data.get_temp::<Held>(held_id(id)))
            .and_then(|held| held.refused)
            .filter(|refused| refused.value == value)
            .map(|refused| refused.why)
    }

    /// The unit an untouched field shows: its size's, the size it follows,
    /// or GiB, the unit a run's disk is stated in.
    fn first_unit(&self) -> SizeUnit {
        self.value
            .or_else(|| self.stand_in.and_then(|(inherited, _)| inherited))
            .map_or(SizeUnit::GiB, SizeUnit::fitting)
    }

    /// What `typed` reads as, in `unit` unless a suffix names another, or
    /// in `unit` whatever it names when `repicked`.
    fn reading(&self, typed: &str, unit: SizeUnit, repicked: bool) -> Reading {
        let typed = typed.trim();
        if typed.is_empty() {
            return if self.stand_in.is_some() {
                Reading::Empty
            } else {
                Reading::Refused("Type a size; this one cannot be left empty.".to_owned())
            };
        }
        let Some((number, suffix)) = parse_size(typed) else {
            return Reading::Refused("That is not a size. Type a number.".to_owned());
        };
        let unit = if repicked {
            unit
        } else {
            suffix.unwrap_or(unit)
        };
        let granules = (number * unit.bytes() as f64 / self.granule as f64).round();
        let bytes = if granules >= (u64::MAX / self.granule) as f64 {
            u64::MAX
        } else {
            granules as u64 * self.granule
        };
        if bytes < self.least {
            Reading::Refused(format!("This takes {} or more.", bound(self.least)))
        } else if bytes > self.most {
            Reading::Refused(format!("This takes {} or less.", bound(self.most)))
        } else {
            Reading::Size(bytes, unit)
        }
    }

    /// Draw the pair `width` wide at the control height of `ui`.
    pub fn show(self, ui: &mut Ui, width: f32) -> SizeFieldOutput {
        let t = Tokens::get(ui.ctx());
        let c = t.color;
        let key = held_id(self.id);
        let mut held: Held = ui.data(|data| data.get_temp(key)).unwrap_or_default();
        if held
            .refused
            .as_ref()
            .is_some_and(|refused| refused.value != self.value)
        {
            held.refused = None;
        }
        let unit = match held.unit {
            Some((value, unit)) if value == self.value => unit,
            _ => self.first_unit(),
        };
        let shown = self
            .value
            .map(|bytes| size_number(bytes, unit))
            .unwrap_or_default();
        let resting = held
            .refused
            .as_ref()
            .map_or_else(|| shown.clone(), |refused| refused.text.clone());
        let mut text = if ui.memory(|memory| memory.has_focus(self.id)) {
            held.draft.clone().unwrap_or_else(|| resting.clone())
        } else {
            held.draft = None;
            resting.clone()
        };

        let height = super::control_height(ui);
        let options: Vec<String> = SizeUnit::ALL
            .iter()
            .map(|unit| unit.label().to_owned())
            .collect();
        let unit_width = super::select_width(ui, &options);
        let number_width = (width - UNIT_GAP - unit_width).max(1.0);
        let ink = if held.refused.is_some() {
            c.err
        } else if self.figure {
            c.text_dim
        } else {
            c.text
        };
        let unit_label = format!("{}, unit", self.label);
        let (response, picked) = ui
            .push_id(self.id, |ui| {
                ui.allocate_ui_with_layout(
                    vec2(width, height),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = UNIT_GAP;
                        let mut field = TextEdit::singleline(&mut text)
                            .id(self.id)
                            .font(theme::field_mono())
                            .text_color(ink)
                            .vertical_align(Align::Center)
                            .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 0));
                        if self.figure {
                            field = field
                                .background_color(c.bg_panel)
                                .horizontal_align(Align::Center);
                        }
                        let response = ui.add_sized(vec2(number_width, height), field);
                        // Following another setting, the unit is as faint as
                        // the figure beside it: neither was set here.
                        let inheriting =
                            text.is_empty() && !response.has_focus() && self.stand_in.is_some();
                        let picked = super::select_with_response_muted(
                            ui,
                            "unit",
                            &unit_label,
                            unit.label(),
                            &options,
                            unit_width,
                            inheriting,
                        )
                        .picked;
                        (response, picked)
                    },
                )
                .inner
            })
            .inner;

        // Reached by Tab or a click, what it shows is selected, so the first
        // key typed replaces it. A click places the caret as it presses, so
        // it is selected again as the click that brought the keyboard ends.
        if response.gained_focus() && ui.input(|input| input.pointer.any_pressed()) {
            held.pressing = true;
        }
        if response.gained_focus() || (held.pressing && response.clicked()) {
            let mut state = TextEdit::load_state(ui.ctx(), self.id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(text.chars().count()),
                )));
            TextEdit::store_state(ui.ctx(), self.id, state);
        }
        if response.clicked() || response.changed() || !response.has_focus() {
            held.pressing = false;
        }

        let was_refused = held.refused.is_some();
        let mut edit = None;
        if response.has_focus() {
            held.draft = Some(text.clone());
        } else if response.lost_focus() {
            held.draft = None;
            let (escaped, entered) = ui.input(|input| {
                (
                    input.key_pressed(egui::Key::Escape),
                    input.key_pressed(egui::Key::Enter),
                )
            });
            if escaped {
                held.refused = None;
            } else if text.trim() != resting || entered {
                edit = self.commit(&mut held, &text, unit, false);
            }
        }
        if let Some(index) = picked {
            let picked = SizeUnit::ALL[index];
            let typed = if response.has_focus() {
                &text
            } else {
                &resting
            };
            edit = self.pick(&mut held, typed, unit, picked).or(edit);
        }
        if held.refused.is_some() != was_refused {
            ui.ctx().request_repaint();
        }

        // In the unit just picked, if one was.
        let unit = match held.unit {
            Some((value, picked)) if value == self.value => picked,
            _ => unit,
        };
        let stand_in = self.stand_in_text(unit);
        if text.is_empty()
            && !response.has_focus()
            && let Some(stand_in) = &stand_in
        {
            let (anchor, align) = if self.figure {
                (response.rect.center(), egui::Align2::CENTER_CENTER)
            } else {
                (
                    egui::pos2(
                        response.rect.left() + tokens::FIELD_TEXT_INSET,
                        response.rect.center().y,
                    ),
                    egui::Align2::LEFT_CENTER,
                )
            };
            ui.painter()
                .text(anchor, align, stand_in, theme::field_mono(), c.text_faint);
        }
        let refusal = held.refused.as_ref().map(|refused| refused.why.clone());
        if refusal.is_some() {
            ui.painter().rect_stroke(
                response.rect,
                t.radius,
                Stroke::new(1.0, c.err),
                egui::StrokeKind::Inside,
            );
        }
        let label = self.label.to_owned();
        let described = refusal.clone();
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_label(label);
            if let Some(stand_in) = stand_in {
                node.set_placeholder(stand_in);
            }
            if let Some(why) = described {
                node.set_description(why);
                node.set_invalid(egui::accesskit::Invalid::True);
            } else {
                node.clear_invalid();
            }
        });
        ui.data_mut(|data| data.insert_temp(key, held));
        SizeFieldOutput {
            edit,
            refusal,
            response,
        }
    }

    /// What stands faint in the empty field, in `unit`: the size it
    /// follows to four significant digits, or the words for none.
    fn stand_in_text(&self, unit: SizeUnit) -> Option<String> {
        self.stand_in.map(|(inherited, none)| {
            inherited.map_or_else(|| none.to_owned(), |bytes| size_number(bytes, unit))
        })
    }

    /// What picking `picked` in place of `unit` does to a field showing
    /// `typed`. A number keeps its figure in the unit picked, as the field's
    /// own size. An empty field keeps following what it follows, restated
    /// in the unit picked, which a number typed next is in. Over text that
    /// is not a size, the pick sets that unit alone.
    fn pick(
        &self,
        held: &mut Held,
        typed: &str,
        unit: SizeUnit,
        picked: SizeUnit,
    ) -> Option<SizeEdit> {
        if picked == unit {
            return None;
        }
        if parse_size(typed).is_some() {
            return self.commit(held, typed, picked, true);
        }
        held.unit = Some((self.value, picked));
        None
    }

    /// Read `typed` as the field's new size, keep the unit it is in, and
    /// say what changed; or hold it, refused, with the reason.
    fn commit(
        &self,
        held: &mut Held,
        typed: &str,
        unit: SizeUnit,
        repicked: bool,
    ) -> Option<SizeEdit> {
        match self.reading(typed, unit, repicked) {
            Reading::Size(bytes, unit) => {
                held.refused = None;
                held.unit = Some((Some(bytes), unit));
                (self.value != Some(bytes)).then_some(SizeEdit::Set(bytes))
            }
            Reading::Empty => {
                held.refused = None;
                held.unit = None;
                self.value.is_some().then_some(SizeEdit::Cleared)
            }
            Reading::Refused(why) => {
                held.refused = Some(Refused {
                    value: self.value,
                    text: typed.trim().to_owned(),
                    why,
                });
                None
            }
        }
    }
}

/// A bound a refusal states: in the largest unit it holds one of, to four
/// significant digits.
fn bound(bytes: u64) -> String {
    let unit = SizeUnit::largest_within(bytes);
    format!("{} {}", size_number(bytes, unit), unit.label())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    /// A size reads in the largest unit that states it whole, and failing
    /// that in the largest it holds one of.
    #[test]
    fn a_size_reads_in_the_largest_unit_that_states_it_whole() {
        assert_eq!(SizeUnit::fitting(1536 * MIB), SizeUnit::MiB);
        assert_eq!(SizeUnit::fitting(10240 * MIB), SizeUnit::GiB);
        assert_eq!(SizeUnit::fitting(3 << 40), SizeUnit::TiB);
        assert_eq!(SizeUnit::fitting(1_760_000_176), SizeUnit::GiB);
        assert_eq!(SizeUnit::fitting(512), SizeUnit::KiB);
        assert_eq!(SizeUnit::fitting(0), SizeUnit::GiB, "nothing reads in GiB");

        assert_eq!(size_number(1536 * MIB, SizeUnit::MiB), "1536");
        assert_eq!(size_number(10 * GIB, SizeUnit::GiB), "10");
        assert_eq!(size_number(1_760_000_176, SizeUnit::GiB), "1.639");
        assert_eq!(size_number(3 * GIB / 2, SizeUnit::GiB), "1.5");
        assert_eq!(size_number(32_768_000, SizeUnit::MiB), "31.25");
    }

    /// A number reads with or without a unit after it, in any case, and a
    /// decimal suffix typed by habit names the binary unit the menu shows.
    #[test]
    fn a_typed_size_reads_its_number_and_the_unit_its_suffix_names() {
        assert_eq!(parse_size("10G"), Some((10.0, Some(SizeUnit::GiB))));
        assert_eq!(parse_size("500 MiB"), Some((500.0, Some(SizeUnit::MiB))));
        assert_eq!(parse_size(" 1.5 "), Some((1.5, None)));
        assert_eq!(parse_size("2 tb"), Some((2.0, Some(SizeUnit::TiB))));
        assert_eq!(parse_size("1,024 k"), Some((1024.0, Some(SizeUnit::KiB))));
        assert_eq!(parse_size("10 GB"), Some((10.0, Some(SizeUnit::GiB))));
        for unreadable in ["", "plenty", "10 PB", "10 gigs", "-1", "GiB", "1e999"] {
            assert_eq!(parse_size(unreadable), None, "{unreadable:?}");
        }
    }

    /// A bare number is in the unit the menu shows; a suffix moves to the
    /// menu; picking a unit keeps the number and changes its unit.
    #[test]
    fn picking_a_unit_keeps_the_number_and_a_suffix_picks_one() {
        let field = SizeField::new(Id::new("size"), "Disk per run", Some(10 * GIB));
        assert_eq!(
            field.reading("10", SizeUnit::GiB, false),
            Reading::Size(10 * GIB, SizeUnit::GiB)
        );
        assert_eq!(
            field.reading("500 MiB", SizeUnit::GiB, false),
            Reading::Size(500 * MIB, SizeUnit::MiB)
        );
        assert_eq!(
            field.reading("10", SizeUnit::MiB, true),
            Reading::Size(10 * MIB, SizeUnit::MiB),
            "10 GiB becomes 10 MiB"
        );
        assert_eq!(
            field.reading("10G", SizeUnit::MiB, true),
            Reading::Size(10 * MIB, SizeUnit::MiB),
            "the unit picked wins over a suffix still in the text"
        );
    }

    /// While the field follows another setting, picking a unit restates
    /// what it follows in that unit and leaves it following: only a typed
    /// number gives it a size of its own, in the unit picked.
    #[test]
    fn picking_a_unit_while_following_restates_the_size_it_follows() {
        let following = SizeField::new(Id::new("cap"), "Disk per run", None)
            .may_be_empty(Some(1536 * MIB), "No cap");
        let mut held = Held::default();
        assert_eq!(
            following.pick(&mut held, "", SizeUnit::MiB, SizeUnit::GiB),
            None,
            "the field still follows"
        );
        assert_eq!(held.unit, Some((None, SizeUnit::GiB)));
        assert_eq!(
            following.stand_in_text(SizeUnit::GiB).as_deref(),
            Some("1.5")
        );
        assert_eq!(
            following.reading("2", SizeUnit::GiB, false),
            Reading::Size(2 * GIB, SizeUnit::GiB),
            "a number typed next is in the unit picked"
        );

        let uncapped =
            SizeField::new(Id::new("cap"), "Disk per run", None).may_be_empty(None, "No cap");
        assert_eq!(
            uncapped.pick(&mut held, "", SizeUnit::GiB, SizeUnit::MiB),
            None
        );
        assert_eq!(
            uncapped.stand_in_text(SizeUnit::MiB).as_deref(),
            Some("No cap")
        );

        let own = SizeField::new(Id::new("own"), "Disk per run", Some(10 * GIB));
        assert_eq!(
            own.pick(&mut Held::default(), "10", SizeUnit::GiB, SizeUnit::MiB),
            Some(SizeEdit::Set(10 * MIB)),
            "a size of its own keeps its figure in the unit picked"
        );
    }

    /// A field that may be left empty reads empty as following its stand-in;
    /// one that may not refuses it, as it refuses what is not a size or is
    /// outside its range, and a typed size is kept in the setting's grain.
    #[test]
    fn a_field_refuses_what_it_does_not_take_and_keeps_its_grain() {
        let required = SizeField::new(Id::new("reserve"), "Disk reserve", Some(2 * GIB));
        assert!(matches!(
            required.reading("", SizeUnit::GiB, false),
            Reading::Refused(_)
        ));
        assert_eq!(
            required.reading("plenty", SizeUnit::GiB, false),
            Reading::Refused("That is not a size. Type a number.".to_owned())
        );

        let capped = SizeField::new(Id::new("cap"), "Disk per run", None)
            .may_be_empty(None, "No cap")
            .range(MIB, u64::from(u32::MAX) * MIB)
            .granule(MIB);
        assert_eq!(capped.reading(" ", SizeUnit::GiB, false), Reading::Empty);
        assert_eq!(
            capped.reading("256 KiB", SizeUnit::GiB, false),
            Reading::Refused("This takes 1 MiB or more.".to_owned())
        );
        assert_eq!(
            capped.reading("5000 TiB", SizeUnit::GiB, false),
            Reading::Refused("This takes 4096 TiB or less.".to_owned())
        );
        assert_eq!(
            capped.reading("1.3", SizeUnit::MiB, false),
            Reading::Size(MIB, SizeUnit::MiB),
            "a size is kept in whole MiB"
        );
    }
}
