//! The eye sheet's bar: the signal, the clock that folds it, its levels and
//! the error rate it is read at, with the mask behind Display, as ViVA's eye
//! diagram assistant and ADS's eye probe set them. A bar too narrow for every
//! control folds the error rate, then the levels, then the clock into the
//! Display menu, so nothing runs under the mask verdict or the export button.

use egui::Ui;
use rspice_results::number_format::grouped_count;
use rspice_results::number_format::typed::FieldUnit;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens;
use rspice_ui_kit::widgets::{
    Button, EntryField, SegmentedWidth, segmented, segmented_natural_width, select_value_width,
    select_with_response,
};

use super::state::{EyeMask, EyeSignal, MaskShape};
use super::{
    EyeClockSignal, EyeDiagramState, EyeSettings, EyeTimebase, MAX_EYE_LEVELS, MIN_EYE_LEVELS,
    OPENING_RATES, parse_eye_timebase,
};
use crate::chrome::bars::bar_label;
use crate::quantity_field::{QuantityField, RowRefusal};

/// Width of the signal and clock selects while the bar has room.
const SELECT_WIDTH: f32 = 140.0;
/// The widest a signal's select grows to show a long name whole.
const SELECT_MAX_WIDTH: f32 = 200.0;
/// Width of the clock kind and error-rate selects while the bar has room.
const SHORT_SELECT_WIDTH: f32 = 96.0;
/// Width of a number typed in the bar or the Display menu.
const NUMBER_WIDTH: f32 = 72.0;
/// The gap between two groups of the bar.
const GROUP_GAP: f32 = 8.0;
/// What the Display button is taken to need before it was first drawn.
const DISPLAY_WIDTH_GUESS: f32 = 80.0;
/// The signal select's first entry: fold what the spectrum reads.
const AS_SPECTRUM: &str = "As the spectrum";
/// The clocks an eye is folded by.
const CLOCKS: [&str; 3] = ["Recovered", "Ideal", "Signal"];
/// The level choices, as the segmented control spells them.
const LEVEL_CHOICES: [&str; 3] = ["2", "3", "4"];

/// A mask file the reader asked for, which the host writes or reads through
/// the application's file exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskFile {
    /// Write the mask's vertices to a text file.
    Save,
    /// Read a custom mask from a text file of vertices.
    Open,
}

/// What the reader did in the bar: the settings they changed, for the host
/// to keep for the result, and a mask file they asked for.
#[derive(Debug, Default)]
pub struct BarChange {
    pub settings: Option<EyeSettings>,
    pub mask_file: Option<MaskFile>,
}

/// The sheet's controls, left in its bar. `signal` is the one the eye folds,
/// and `sources` are the signals the analysis saved, in the order it saved
/// them.
pub fn domain_bar(
    ui: &mut Ui,
    eye: &EyeDiagramState,
    signal: &EyeSignal,
    sources: &[EyeSignal],
) -> BarChange {
    let before = eye.settings().clone();
    let mut settings = before.clone();

    let mut names = Vec::with_capacity(sources.len() + 1);
    names.push(match settings.fold.source {
        None => format!("{AS_SPECTRUM} \u{b7} {}", signal.name),
        Some(_) => AS_SPECTRUM.to_owned(),
    });
    names.extend(sources.iter().map(|source| source.name.clone()));
    let shown = settings.fold.source.as_deref().unwrap_or(&names[0]);
    let fold = Fold::measure(ui, &settings, shown);

    bar_label(ui, "Signal");
    let width = signal_select_width(ui, shown);
    let source = select_with_response(ui, "rspice.eye.source", "Signal", shown, &names, width);
    if settings.fold.source.is_none() {
        source.response.on_hover_text(format!(
            "Folds the signal the spectrum reads: {}.",
            signal.name
        ));
    }
    if let Some(picked) = source.picked {
        settings.fold.source = (picked > 0).then(|| names[picked].clone());
    }

    if !fold.clock {
        ui.add_space(GROUP_GAP);
        bar_label(ui, "Clock");
        clock_controls(ui, &mut settings, sources).on_bar(ui);
    }

    if !fold.levels {
        ui.add_space(GROUP_GAP);
        bar_label(ui, "Levels");
        levels_control(ui, &mut settings);
    }
    if !fold.rate {
        ui.add_space(GROUP_GAP);
        bar_label(ui, "BER");
        rate_select(ui, &mut settings);
    }

    ui.add_space(GROUP_GAP);
    let mut mask_file = None;
    display_menu(
        ui,
        eye,
        &mut settings,
        (signal, sources),
        fold,
        &mut mask_file,
    );
    settings.mask.clear_test();
    let mut held = before;
    held.mask.clear_test();
    BarChange {
        settings: (settings != held && settings.validate().is_ok()).then_some(settings),
        mask_file,
    }
}

/// What the eye's mask test found, right in the bar: the samples inside it
/// and how far it clears the eye. Empty while the mask is off.
pub fn outputs(ui: &mut Ui, eye: &EyeDiagramState, significant_digits: usize) {
    let settings = eye.settings();
    if !settings.show_mask || eye.data.traces.is_empty() {
        return;
    }
    let mask = &settings.mask;
    let clearance = mask.clearance.map_or_else(
        || "—".to_owned(),
        |clearance| format!("{} %", significant(100.0 * clearance, significant_digits)),
    );
    let verdict = if mask.violation_count > 0 {
        format!("{} in mask · {clearance}", mask.violation_count)
    } else {
        format!("Mask clear · {clearance}")
    };
    let tone = if mask.violation_count > 0 {
        tokens::Tokens::get(ui.ctx()).color.err
    } else {
        tokens::Tokens::get(ui.ctx()).color.text_dim
    };
    ui.label(
        egui::RichText::new(verdict)
            .font(theme::mono(tokens::FS_0, FontWeight::Regular))
            .color(tone),
    )
    .on_hover_text(format!(
        "{} of {} samples fall inside the mask; it clears the eye by {clearance}",
        grouped_count(mask.violation_count),
        grouped_count(mask.total_samples)
    ));
}

fn significant(value: f64, digits: usize) -> String {
    rspice_ui_kit::plot::fmt_column_reading(value, "", digits)
        .trim()
        .to_owned()
}

/// The clock that folds the eye and what it needs: an ideal clock's rate and
/// offset, or a clock signal and its threshold. Hands back why one of its
/// fields refused what was typed.
fn clock_controls(ui: &mut Ui, settings: &mut EyeSettings, sources: &[EyeSignal]) -> RowRefusal {
    let mut refused = RowRefusal::default();
    let kind = if settings.fold.clock.is_some() {
        2
    } else if matches!(settings.fold.timebase, EyeTimebase::Explicit { .. }) {
        1
    } else {
        0
    };
    let names: Vec<String> = CLOCKS.iter().map(|&name| name.to_owned()).collect();
    let picked = select_with_response(
        ui,
        "rspice.eye.clock",
        "Clock",
        CLOCKS[kind],
        &names,
        SHORT_SELECT_WIDTH,
    );
    let hint = match kind {
        0 => "Recovers the bit period from the signal's own crossings",
        1 => "Folds at the rate you state, from the offset you state",
        _ => "Starts every acquisition at a rising edge of a clock signal",
    };
    picked.response.on_hover_text(hint);
    if let Some(choice) = picked.picked
        && choice != kind
    {
        settings.fold.clock = None;
        settings.fold.offset = None;
        match choice {
            0 => settings.fold.timebase = EyeTimebase::Auto,
            1 => {
                // Start from the period on screen, which the reader then edits.
                let unit_interval = match settings.fold.timebase {
                    EyeTimebase::Explicit { unit_interval } => unit_interval,
                    EyeTimebase::Auto => 1e-9,
                };
                settings.fold.timebase = EyeTimebase::Explicit { unit_interval };
            }
            _ => {
                settings.fold.timebase = EyeTimebase::Auto;
                settings.fold.clock = sources.first().map(|signal| EyeClockSignal {
                    signal: signal.name.clone(),
                    threshold: 0.0,
                });
            }
        }
    }

    if let EyeTimebase::Explicit { unit_interval } = settings.fold.timebase
        && settings.fold.clock.is_none()
    {
        let time = FieldUnit::new("s");
        let shown = time.print(unit_interval);
        let id = egui::Id::new("rspice.eye.rate");
        let typed = EntryField::new(id, "Data rate or unit interval", &shown, NUMBER_WIDTH)
            .hint("2.5G · 400p")
            .show(ui, parse_eye_timebase);
        if let Some(unit_interval) = refused.note(typed) {
            settings.fold.timebase = EyeTimebase::Explicit { unit_interval };
        }
        bar_label(ui, "from");
        let typed = quantity("offset", "Fold offset", settings.fold.offset, &time)
            .may_be_empty("start")
            .show(ui, |_| Ok(()));
        if let Some(offset) = refused.note(typed) {
            settings.fold.offset = offset;
        }
    }

    if let Some(clock) = settings.fold.clock.as_mut() {
        let names: Vec<String> = sources.iter().map(|source| source.name.clone()).collect();
        let width = signal_select_width(ui, &clock.signal);
        let picked = select_with_response(
            ui,
            "rspice.eye.clock-signal",
            "Clock signal",
            &clock.signal,
            &names,
            width,
        );
        if let Some(index) = picked.picked {
            clock.signal = names[index].clone();
        }
        bar_label(ui, "at");
        let unit = sources
            .iter()
            .find(|source| source.name == clock.signal)
            .map_or("", |source| &source.unit);
        let unit = FieldUnit::new(unit);
        let typed = quantity(
            "clock-threshold",
            "Clock threshold",
            Some(clock.threshold),
            &unit,
        )
        .show(ui, |_| Ok(()));
        if let Some(Some(threshold)) = refused.note(typed) {
            clock.threshold = threshold;
        }
    }
    refused
}

fn levels_control(ui: &mut Ui, settings: &mut EyeSettings) {
    let mut index =
        usize::from(settings.levels.clamp(MIN_EYE_LEVELS, MAX_EYE_LEVELS) - MIN_EYE_LEVELS);
    if segmented(
        ui,
        "rspice.eye.levels",
        &LEVEL_CHOICES,
        &mut index,
        SegmentedWidth::Natural,
    ) {
        settings.levels = MIN_EYE_LEVELS + u8::try_from(index).unwrap_or(0);
    }
}

/// How wide the select of a signal named `name` stands: the bar's own width,
/// or as wide as a longer name needs.
fn signal_select_width(ui: &Ui, name: &str) -> f32 {
    select_value_width(ui, name).clamp(SELECT_WIDTH, SELECT_MAX_WIDTH)
}

/// An error rate as the bar spells it.
fn rate_label(rate: f64) -> String {
    format!("{rate:e}")
}

fn rate_select(ui: &mut Ui, settings: &mut EyeSettings) {
    let names: Vec<String> = OPENING_RATES.iter().map(|&rate| rate_label(rate)).collect();
    let picked = select_with_response(
        ui,
        "rspice.eye.ber",
        "Error rate",
        &rate_label(settings.opening_ber),
        &names,
        SHORT_SELECT_WIDTH,
    );
    picked
        .response
        .on_hover_text("The error rate the opening and total jitter are read at");
    if let Some(index) = picked.picked {
        settings.opening_ber = OPENING_RATES[index];
    }
}

/// Which of the bar's groups stand in the Display menu for want of room.
#[derive(Debug, Clone, Copy, Default)]
struct Fold {
    clock: bool,
    levels: bool,
    rate: bool,
}

impl Fold {
    /// What the bar's groups need against the width it has, with each
    /// select as narrow as the bar narrows it before anything folds: the
    /// width its value needs. The Display button is measured as it was last
    /// drawn.
    fn measure(ui: &Ui, settings: &EyeSettings, signal: &str) -> Self {
        let gap = ui.spacing().item_spacing.x;
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        let words = |text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
                .size()
                .x
                + gap
        };
        let select = |value: &str, width: f32| select_value_width(ui, value).min(width) + gap;
        let source = words("Signal") + select(signal, SELECT_MAX_WIDTH);
        let kind = if settings.fold.clock.is_some() {
            CLOCKS[2]
        } else if matches!(settings.fold.timebase, EyeTimebase::Explicit { .. }) {
            CLOCKS[1]
        } else {
            CLOCKS[0]
        };
        let mut clock = GROUP_GAP + words("Clock") + select(kind, SHORT_SELECT_WIDTH);
        if let Some(signal) = &settings.fold.clock {
            clock += select(&signal.signal, SELECT_MAX_WIDTH) + words("at") + NUMBER_WIDTH + gap;
        } else if matches!(settings.fold.timebase, EyeTimebase::Explicit { .. }) {
            clock += NUMBER_WIDTH + gap + words("from") + NUMBER_WIDTH + gap;
        }
        let levels =
            GROUP_GAP + words("Levels") + segmented_natural_width(ui, &LEVEL_CHOICES) + gap;
        let rate = GROUP_GAP
            + words("BER")
            + select(&rate_label(settings.opening_ber), SHORT_SELECT_WIDTH);
        let display = GROUP_GAP
            + ui.data(|data| data.get_temp::<f32>(display_width_id(ui)))
                .unwrap_or(DISPLAY_WIDTH_GUESS);
        let room = ui.available_width();
        let rate_folds = room < source + clock + levels + rate + display;
        let levels_fold = rate_folds && room < source + clock + levels + display;
        Self {
            clock: levels_fold && room < source + clock + display,
            levels: levels_fold,
            rate: rate_folds,
        }
    }
}

fn display_width_id(ui: &Ui) -> egui::Id {
    ui.id().with("rspice.eye.display-width")
}

fn display_menu(
    ui: &mut Ui,
    eye: &EyeDiagramState,
    settings: &mut EyeSettings,
    (signal, sources): (&EyeSignal, &[EyeSignal]),
    fold: Fold,
    mask_file: &mut Option<MaskFile>,
) {
    let display = Button::new("Display")
        .menu()
        .accessible_label("Eye display options")
        .show(ui);
    let width = display.rect.width();
    ui.data_mut(|data| data.insert_temp(display_width_id(ui), width));
    rspice_ui_kit::widgets::menu_popup(&display)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            egui::Grid::new("rspice.eye.display")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    if fold.clock {
                        bar_label(ui, "Clock");
                        let refused = ui
                            .horizontal(|ui| clock_controls(ui, settings, sources))
                            .inner;
                        ui.end_row();
                        refused.in_grid(ui);
                    }
                    if fold.levels {
                        bar_label(ui, "Levels");
                        levels_control(ui, settings);
                        ui.end_row();
                    }
                    if fold.rate {
                        bar_label(ui, "BER");
                        rate_select(ui, settings);
                        ui.end_row();
                    }
                    mask_rows(ui, eye, settings, signal, mask_file);
                });
        });
}

/// The mask: whether it is drawn, its shape and size, where it sits and how
/// much larger it is tested, a fit to the eye, and its text file.
fn mask_rows(
    ui: &mut Ui,
    eye: &EyeDiagramState,
    settings: &mut EyeSettings,
    signal: &EyeSignal,
    mask_file: &mut Option<MaskFile>,
) {
    bar_label(ui, "Mask");
    ui.checkbox(&mut settings.show_mask, "Draw and test");
    ui.end_row();

    let (intervals, level) = (FieldUnit::new("UI"), FieldUnit::new(&signal.unit));
    let mask = &mut settings.mask;
    bar_label(ui, "Shape");
    let names: Vec<String> = MaskShape::ALL
        .iter()
        .map(|shape| shape.label().to_owned())
        .collect();
    let picked = select_with_response(
        ui,
        "rspice.eye.mask-shape",
        "Mask shape",
        mask.shape.label(),
        &names,
        SHORT_SELECT_WIDTH,
    );
    if let Some(index) = picked.picked {
        let shape = MaskShape::ALL[index];
        if shape == MaskShape::Custom && mask.vertices.len() < 3 {
            // A custom mask starts as the shape it replaces.
            mask.vertices = mask.outline(eye.mask_frame().amplitude);
        }
        mask.shape = shape;
    }
    ui.end_row();

    if mask.shape != MaskShape::Custom {
        bar_label(ui, "Size");
        let mut refused = RowRefusal::default();
        ui.horizontal(|ui| {
            let typed = quantity("mask-width", "Mask width", Some(mask.width_ui), &intervals).show(
                ui,
                |typed| {
                    let width_ui = typed.unwrap_or(mask.width_ui);
                    EyeMask {
                        width_ui,
                        ..mask.clone()
                    }
                    .validate()
                },
            );
            if let Some(Some(width)) = refused.note(typed) {
                mask.width_ui = width;
            }
            let typed = quantity("mask-height", "Mask height", mask.height, &level)
                .may_be_empty("auto")
                .show(ui, |height| {
                    EyeMask {
                        height,
                        ..mask.clone()
                    }
                    .validate()
                });
            if let Some(height) = refused.note(typed) {
                mask.height = height;
            }
        });
        ui.end_row();
        refused.in_grid(ui);
    }
    if mask.shape == MaskShape::Hexagon {
        bar_label(ui, "Flat");
        let typed =
            quantity("mask-flat", "Mask flat", Some(mask.flat_ui), &intervals).show(ui, |typed| {
                let flat_ui = typed.unwrap_or(mask.flat_ui);
                EyeMask {
                    flat_ui,
                    ..mask.clone()
                }
                .validate()
            });
        let mut refused = RowRefusal::default();
        if let Some(Some(flat)) = refused.note(typed) {
            mask.flat_ui = flat;
        }
        ui.end_row();
        refused.in_grid(ui);
    }

    bar_label(ui, "Offset");
    let mut refused = RowRefusal::default();
    ui.horizontal(|ui| {
        let typed = quantity(
            "mask-offset-ui",
            "Mask offset in time",
            Some(mask.offset_ui),
            &intervals,
        )
        .may_be_empty("0 UI")
        .show(ui, |_| Ok(()));
        if let Some(offset) = refused.note(typed) {
            mask.offset_ui = offset.unwrap_or(0.0);
        }
        let nothing = format!("0 {}", signal.unit);
        let nothing = nothing.trim_end();
        let typed = quantity(
            "mask-offset-v",
            "Mask offset in level",
            Some(mask.offset_v),
            &level,
        )
        .may_be_empty(nothing)
        .show(ui, |_| Ok(()));
        if let Some(offset) = refused.note(typed) {
            mask.offset_v = offset.unwrap_or(0.0);
        }
    });
    ui.end_row();
    refused.in_grid(ui);

    bar_label(ui, "Margin");
    let percent = FieldUnit::new("%");
    let typed = quantity(
        "mask-margin",
        "Mask margin",
        Some(100.0 * mask.margin),
        &percent,
    )
    .may_be_empty("0 %")
    .show(ui, |typed| {
        let margin = typed.unwrap_or(0.0) / 100.0;
        EyeMask {
            margin,
            ..mask.clone()
        }
        .validate()
    });
    let mut refused = RowRefusal::default();
    if let Some(margin) = refused.note(typed) {
        mask.margin = margin.unwrap_or(0.0) / 100.0;
    }
    ui.end_row();
    refused.in_grid(ui);

    ui.label("");
    ui.horizontal(|ui| {
        let traces = || {
            eye.data
                .traces
                .iter()
                .map(|trace| (trace.time.as_slice(), trace.amplitude.as_slice()))
        };
        if ui
            .add_enabled(!eye.data.traces.is_empty(), egui::Button::new("Fit to eye"))
            .on_hover_text("The largest mask of this shape the eye clears")
            .clicked()
            && let Some(fitted) = mask.fitted(eye.mask_frame(), traces())
        {
            *mask = fitted;
        }
    });
    ui.end_row();

    bar_label(ui, "File");
    ui.horizontal(|ui| {
        if ui
            .button("Open mask\u{2026}")
            .on_hover_text("A custom mask from a text file of vertices")
            .clicked()
        {
            *mask_file = Some(MaskFile::Open);
            ui.close();
        }
        if ui
            .button("Save mask\u{2026}")
            .on_hover_text("The mask's vertices, one per line, in a text file")
            .clicked()
        {
            *mask_file = Some(MaskFile::Save);
            ui.close();
        }
        if ui
            .button("Copy as text")
            .on_hover_text("The mask's vertices, one per line, as a mask file holds them")
            .clicked()
        {
            ui.ctx().copy_text(mask.to_text(eye.mask_frame().amplitude));
        }
    });
    ui.end_row();

    bar_label(ui, "Vertices");
    let mut refused = RowRefusal::default();
    vertices_field(ui, mask, &mut refused);
    ui.end_row();
    refused.in_grid(ui);
}

/// A custom mask's vertices as the text file spells them, edited in place:
/// paste a mask file here to use it.
fn vertices_field(ui: &mut Ui, mask: &mut EyeMask, refused: &mut RowRefusal) {
    let shown = if mask.shape == MaskShape::Custom {
        mask.vertices
            .iter()
            .map(|(x, y)| format!("{x} {y}"))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        String::new()
    };
    let output = EntryField::new(
        egui::Id::new("rspice.eye.mask-vertices"),
        "Mask vertices",
        &shown,
        2.0 * NUMBER_WIDTH + 40.0,
    )
    .rows(4)
    .hint("unit intervals volts, one per line")
    .show(ui, EyeMask::from_text);
    if let Some(read) = refused.note(output) {
        mask.shape = MaskShape::Custom;
        mask.vertices = read.vertices;
    }
}

/// A field of the bar or the Display menu for `value`.
fn quantity<'a>(
    id: &str,
    label: &'a str,
    value: Option<f64>,
    unit: &'a FieldUnit,
) -> QuantityField<'a> {
    let id = egui::Id::new("rspice.eye").with(id);
    QuantityField::new(id, label, value, unit, NUMBER_WIDTH)
}
