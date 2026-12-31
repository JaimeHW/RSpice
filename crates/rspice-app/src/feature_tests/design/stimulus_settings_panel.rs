//! A stimulus's settings down the right panel: the fields of every type, each
//! on the panel's one column for labels and one for values, in the order the
//! Tab key visits them; and the point the reader chose on the plot, brought
//! into view in its table.

use egui::accesskit::Role;
use egui::{Key, Modifiers, Pos2, Rect, vec2};
use rspice_app_design::workbench::design::inspector::stimulus as panel;
use rspice_app_design::workbench::state::stimulus_editor::{read_field, write_field};
use rspice_app_state::state::stimulus_library::definition::{StimulusFamily, StimulusKind};
use rspice_app_state::state::stimulus_library::{fixtures, ownership};
use rspice_app_state::state::{ComponentType, PropertySheet};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_ui_kit::raster::HeadlessContext as _;

use super::super::replay::{Control, PRIMARY, Replay, controls};
use crate::workbench::RSpiceApp;

/// Narrower than the panel gets, the narrowest it gets, its width when
/// nobody has dragged it, and wider than it goes.
const WIDTHS: [f32; 4] = [260.0, NARROWEST, 312.0, 480.0];
/// The narrowest the shell lets the panel be dragged.
const NARROWEST: f32 = 278.0;
/// Tall enough for the longest sheet with every section open.
const HEIGHT: f32 = 2_000.0;

/// The small-signal layer and the operating point, under the shape.
const BIAS: [&str; 3] = ["dc", "ac", "acphase"];

/// One frame of the panel: its controls and every run of text it painted,
/// with where each was clipped.
struct Drawn {
    controls: Vec<Control>,
    texts: Vec<(String, Rect, Rect)>,
}

impl Drawn {
    /// The control that edits the field called `name`. A choice is announced
    /// by its label, which leaves the card's word out where the panel is too
    /// narrow for it.
    fn field(&self, name: &str) -> Option<&Control> {
        let short = name.rsplit_once(" (").map_or(name, |(short, _)| short);
        self.controls.iter().find(|control| match control.role {
            Role::TextInput => control.label.starts_with(name),
            Role::ComboBox | Role::Switch | Role::CheckBox => control.label.starts_with(short),
            _ => false,
        })
    }
}

/// The right panel by itself, as the shell draws it: a body that scrolls.
struct Panel {
    ctx: egui::Context,
    width: f32,
    time: f64,
}

impl Panel {
    fn new(width: f32) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            width,
            time: 0.0,
        }
    }

    fn draw(&mut self, app: &mut RSpiceApp, mut events: Vec<egui::Event>) -> Drawn {
        let mut drawn = None;
        for _ in 0..3 {
            self.time += 0.1;
            let output = self.ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, HEIGHT))),
                    time: Some(self.time),
                    focused: true,
                    events: std::mem::take(&mut events),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            egui::ScrollArea::vertical()
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    rspice_ui_kit::panels::panel_body(ui, |ui| {
                                        panel::show(ui, &mut app.design_cx());
                                    });
                                });
                        });
                },
            );
            let mut texts = Vec::new();
            for clipped in &output.shapes {
                texts_in(&clipped.shape, clipped.clip_rect, &mut texts);
            }
            let tree = output
                .platform_output
                .accesskit_update
                .expect("a frame with AccessKit on publishes its tree");
            drawn = Some(Drawn {
                controls: controls(&tree),
                texts,
            });
        }
        drawn.expect("three frames were drawn")
    }

    /// Press the head of the folded section called `name`, if there is one.
    fn unfold(&mut self, app: &mut RSpiceApp, name: &str) {
        let shown = self.draw(app, Vec::new());
        let Some(at) = shown
            .controls
            .iter()
            .find(|control| control.label == name && control.role != Role::Label)
            .map(|control| control.center)
        else {
            return;
        };
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.draw(app, vec![egui::Event::PointerMoved(at), press(true)]);
        self.draw(app, vec![press(false)]);
    }
}

fn texts_in(shape: &egui::epaint::Shape, clip: Rect, out: &mut Vec<(String, Rect, Rect)>) {
    match shape {
        egui::epaint::Shape::Text(text) => out.push((
            text.galley.text().to_owned(),
            Rect::from_min_size(text.pos, text.galley.size()),
            clip,
        )),
        egui::epaint::Shape::Vec(shapes) => {
            for shape in shapes {
                texts_in(shape, clip, out);
            }
        }
        _ => {}
    }
}

/// The names of the fields the panel edits for a stimulus of `family`, down
/// the panel: the shape's in its sheet's order, the jitter of a bit sequence,
/// the operating point and the small-signal layer, and the distortion tones.
/// A point list and the added tones are tables, and a wave file has its file
/// and nothing of a table file's import.
fn fields_down_the_panel(
    sheet: &PropertySheet,
    kind: ComponentType,
    family: StimulusFamily,
) -> Vec<String> {
    let shape = ownership::family_fields(kind);
    let named = |names: &[&str]| {
        names
            .iter()
            .filter_map(|name| sheet.get(name))
            .map(|definition| definition.display_name.clone())
            .collect::<Vec<_>>()
    };
    let of_the_shape = |jitter: bool| {
        sheet
            .iter()
            .filter(|definition| {
                let name = definition.name.as_str();
                shape.contains(&name)
                    && !BIAS.contains(&name)
                    && !["pwl_data", "tones"].contains(&name)
                    && (family != StimulusFamily::WaveFile || name == "file")
            })
            .filter(|definition| (definition.category == "Jitter") == jitter)
            .map(|definition| definition.display_name.clone())
            .collect::<Vec<_>>()
    };
    let distortion = ownership::shared_drive_fields()
        .iter()
        .copied()
        .filter(|name| !BIAS.contains(name))
        .collect::<Vec<_>>();
    [
        of_the_shape(false),
        of_the_shape(true),
        named(&BIAS),
        named(&distortion),
    ]
    .concat()
}

/// Every type, on either quantity and at every width of the panel, has its
/// fields down the panel in one order, on one column of values, and nothing
/// of it past the panel's edge, nor cut short where the panel can be that
/// narrow.
#[test]
fn every_type_has_all_its_fields_down_the_panel_in_one_column() {
    for (family, kind) in StimulusFamily::ALL.into_iter().flat_map(|family| {
        [StimulusKind::Voltage, StimulusKind::Current].map(|kind| (family, kind))
    }) {
        let mut app = RSpiceApp::test_instance();
        let library = &mut app.state.model.workspace.content.stimulus_library;
        let Ok(held) = library.new_definition(family, kind) else {
            continue;
        };
        let (name, component) = (held.name().to_owned(), held.component_type());
        app.state.design.selected_stimulus_definition = Some(name);
        app.state.workbench.workspace = Workspace::Stimulus;
        let sheet = app
            .state
            .design
            .property_registry
            .get(component)
            .expect("every source has a sheet");
        let fields = fields_down_the_panel(sheet, component, family);
        assert!(fields.len() >= 7, "{family:?}: {fields:?}");

        for width in WIDTHS {
            let at = format!("{family:?} {kind:?} at {width}");
            let mut panel = Panel::new(width);
            panel.unfold(&mut app, "Jitter");
            panel.unfold(&mut app, "Distortion tones");
            let drawn = panel.draw(&mut app, Vec::new());

            let mut above = f32::NEG_INFINITY;
            let mut column: Option<Rect> = None;
            for field in &fields {
                let control = drawn.field(field).unwrap_or_else(|| {
                    panic!(
                        "{at}: nothing edits {field:?}: {:?}",
                        drawn
                            .controls
                            .iter()
                            .map(|control| (control.role, control.label.as_str()))
                            .collect::<Vec<_>>()
                    )
                });
                assert!(
                    control.center.y > above,
                    "{at}: {field:?} stands above the field before it"
                );
                above = control.center.y;
                if !matches!(control.role, Role::TextInput | Role::ComboBox) {
                    continue;
                }
                // The file picker shares the last part of the file field.
                let mut rect = control.rect;
                if let Some(picker) = drawn.controls.iter().find(|button| {
                    button.role == Role::Button
                        && button.label == "Choose a data file…"
                        && (button.center.y - control.center.y).abs() < 1.0
                }) {
                    assert!(
                        rect.right() <= picker.rect.left(),
                        "{at}: the picker overlaps the field"
                    );
                    rect = rect.union(picker.rect);
                }
                let column = *column.get_or_insert(rect);
                assert!(
                    (rect.left() - column.left()).abs() < 0.6
                        && (rect.right() - column.right()).abs() < 0.6,
                    "{at}: {field:?} is at {rect:?}, off the column of {column:?}"
                );
            }

            for (text, rect, clip) in &drawn.texts {
                // A value longer than its field scrolls inside it.
                let in_a_field = drawn.controls.iter().any(|control| {
                    control.role == Role::TextInput && control.rect.expand(1.0).contains(rect.min)
                });
                if text.trim().is_empty() || in_a_field {
                    continue;
                }
                assert!(
                    rect.left() >= -0.5
                        && rect.right() <= width + 0.5
                        && rect.right() <= clip.right() + 0.5,
                    "{at}: {text:?} is cut at {rect:?} in {clip:?}"
                );
                // A button's own words may end as a shortened text does.
                let whole = drawn.controls.iter().any(|control| control.label == *text);
                assert!(
                    whole || width < NARROWEST || !text.ends_with('\u{2026}'),
                    "{at}: {text:?} is shortened"
                );
            }
        }
    }
}

/// The fixture library open in the Stimulus Library on `selection`.
fn library_on(selection: &str) -> Replay {
    let mut app = RSpiceApp::test_instance();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some(selection.to_owned());
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    replay
}

/// Tab goes down the panel in the order it shows: from a pulse's first level
/// through its times to the operating point, the small-signal layer and the
/// head of the folded tones. A value typed on the way is the stimulus's.
#[test]
fn tab_goes_down_the_panel_and_takes_what_was_typed() {
    let mut replay = library_on("bridge_cal_step");
    replay.click("Initial value (V1) *", Role::TextInput);
    replay.key(Key::A, PRIMARY);
    replay.type_text("-5m");
    let mut visited = Vec::new();
    for _ in 0..13 {
        replay.key(Key::Tab, Modifiers::NONE);
        let tree = replay
            .frame(Vec::new())
            .platform_output
            .accesskit_update
            .expect("a frame with AccessKit on publishes its tree");
        visited.extend(
            tree.nodes
                .iter()
                .find(|(id, _)| *id == tree.focus)
                .and_then(|(_, node)| node.label())
                .map(str::to_owned),
        );
    }
    assert_eq!(
        visited,
        [
            "Pulsed value (V2) *",
            "Delay time (TD)",
            "Rise time (TR)",
            "Fall time (TF)",
            "Pulse width (PW)",
            "Period (PER)",
            "Pulse count (NP)",
            "Frequency (1/PER)",
            "Duty cycle (PW/PER)",
            "DC level",
            "AC magnitude",
            "AC phase",
            "Distortion tones",
        ]
    );
    let held = replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name("bridge_cal_step")
        .expect("fixture");
    assert_eq!(read_field(held, "v1"), "-5m");
}

/// What is typed is drawn before the field is left: the plot follows each
/// key.
#[test]
fn the_plot_follows_a_value_typed_in_the_panel() {
    let mut replay = library_on("bridge_cal_step");
    let step = |controls: &[Control]| {
        controls
            .iter()
            .any(|control| control.label == "\u{394} 1.01 V" || control.value == "\u{394} 1.01 V")
    };
    let shown = replay.frames(Vec::new());
    assert!(!step(&shown), "the step is 20 mV to begin with");
    let level = shown
        .into_iter()
        .find(|control| control.role == Role::TextInput && control.label.contains("(V2)"))
        .expect("the second level")
        .label;
    replay.click(&level, Role::TextInput);
    replay.key(Key::A, PRIMARY);
    replay.type_text("1");
    let shown = replay.frames(Vec::new());
    assert!(
        replay
            .app
            .state
            .design
            .stimulus_editor
            .pending_field()
            .is_some(),
        "the field is still being typed into"
    );
    assert!(
        step(&shown),
        "the page does not draw the level being typed: {:?}",
        shown
            .iter()
            .filter(|control| control.label.contains('\u{394}') || control.value.contains('\u{394}'))
            .collect::<Vec<_>>()
    );
}

/// A point pressed on the plot is selected in the table, and the panel
/// scrolls to its row.
#[test]
fn a_point_pressed_on_the_plot_brings_its_row_into_view() {
    let mut replay = library_on("vdd_ramp_1ms");
    let points = (0..60)
        .map(|index| format!("{index}u {}", index % 2))
        .collect::<Vec<_>>()
        .join(" ");
    let library = &mut replay.app.state.model.workspace.content.stimulus_library;
    let mut held = library.by_name("vdd_ramp_1ms").cloned().expect("fixture");
    write_field(&mut held, "pwl_data", &points);
    library.replace(held).expect("the library takes the table");
    let shown = replay.frames(Vec::new());
    let row = |controls: &[Control]| {
        controls
            .iter()
            .find(|control| control.label == "Edit Time: 59u")
            .map(|control| control.rect)
    };
    assert_eq!(
        row(&shown),
        None,
        "the last point is under the panel's edge"
    );

    // The points are the plot's small rings; nothing else on screen is.
    let last = replay
        .frame(Vec::new())
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::epaint::Shape::Circle(ring)
                if (ring.radius - 3.0).abs() < 0.01 && (ring.stroke.width - 1.2).abs() < 0.01 =>
            {
                Some(ring.center)
            }
            _ => None,
        })
        .max_by(|left, right| left.x.total_cmp(&right.x))
        .expect("the plot draws its points");
    let mut shown = replay.press_at(last);
    // The panel moves there over a few frames.
    for _ in 0..10 {
        shown = replay.frames(Vec::new());
    }
    let row = row(&shown).expect("the pressed point's row is drawn");
    assert!(
        row.top() > 0.0 && row.bottom() <= 1_000.0,
        "the row is in view: {row:?}"
    );
}
