//! Capturing a key chord from live input.
//!
//! A capture is only committed when the chord is complete — a bare modifier or
//! an in-progress multi-stroke sequence stays pending rather than binding
//! something the user did not finish typing. Escape always cancels and leaves
//! the previous binding intact, so entering capture can never lose a shortcut
//! by accident.

use super::*;
use crate::state::command_catalog::CommandCatalog;
use crate::workbench::framework::command_registry::Registry;
use rspice_app_workbench::workbench::app_state::session::shortcuts::runtime_command_platform;

pub(super) fn key_capture_control(
    ui: &mut Ui,
    label: &str,
    accessible: &str,
    recording: bool,
    empty: bool,
    max_width: f32,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let enabled = ui.is_enabled();
    let font = theme::mono(tokens::FS_0, FontWeight::Medium);
    let color = if empty {
        t.color.text_faint
    } else {
        t.color.text
    };
    let galley = ui.fonts_mut(|fonts| fonts.layout_no_wrap(label.to_owned(), font, color));
    let width = (galley.size().x + 14.0)
        .max(KEY_CAPTURE_MIN_WIDTH)
        .min(max_width.max(1.0));
    let height = if ui.ctx().content_rect().width() <= 560.0 {
        44.0
    } else {
        t.metrics.ctl_h.max(25.0)
    };
    let (rect, mut response) = ui.allocate_exact_size(
        egui::vec2(width, height),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, accessible));
    let hover = ui.ctx().animate_bool_with_time(
        response.id,
        enabled && response.hovered(),
        ui.style().animation_time,
    );
    let fill = if recording {
        mix(t.color.bg_inset, t.color.accent_dim, 0.65)
    } else if response.is_pointer_button_down_on() {
        t.color.bg_active
    } else {
        mix(t.color.bg_inset, t.color.bg_hover, hover)
    };
    let opacity = if enabled { 1.0 } else { 0.4 };
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::same(2),
        fill.gamma_multiply(opacity),
    );
    let border_color = t.color.border_strong.gamma_multiply(opacity);
    if empty {
        paint_dashed_rect(ui.painter(), rect, border_color);
    } else {
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(2),
            Stroke::new(1.0, border_color),
            egui::StrokeKind::Inside,
        );
    }
    ui.painter().with_clip_rect(rect).galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color.gamma_multiply(opacity),
    );
    if enabled {
        response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    theme::paint_focus_ring_outset(ui, &response, rect);
    response
}

pub(super) fn paint_dashed_rect(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = Stroke::new(1.0, color);
    let step = 5.0;
    let dash = 3.0;
    let mut x = rect.left() + 1.0;
    while x < rect.right() - 1.0 {
        let end = (x + dash).min(rect.right() - 1.0);
        painter.line_segment(
            [egui::pos2(x, rect.top()), egui::pos2(end, rect.top())],
            stroke,
        );
        painter.line_segment(
            [egui::pos2(x, rect.bottom()), egui::pos2(end, rect.bottom())],
            stroke,
        );
        x += step;
    }
    let mut y = rect.top() + 1.0;
    while y < rect.bottom() - 1.0 {
        let end = (y + dash).min(rect.bottom() - 1.0);
        painter.line_segment(
            [egui::pos2(rect.left(), y), egui::pos2(rect.left(), end)],
            stroke,
        );
        painter.line_segment(
            [egui::pos2(rect.right(), y), egui::pos2(rect.right(), end)],
            stroke,
        );
        y += step;
    }
}

pub fn process_key_capture(ctx: &Context, editor: &mut ShortcutEditorState, registry: &Registry) {
    let Some(target) = editor.recording else {
        return;
    };
    let platform = runtime_command_platform(ctx);
    let events = ctx.input(|input| {
        input
            .events
            .iter()
            .filter_map(|event| crate::ui::input::key_press(event, input.modifiers))
            .collect::<Vec<_>>()
    });

    for (key, modifiers) in events {
        if editor.recording != Some(target) {
            break;
        }
        ctx.input_mut(|input| {
            crate::ui::input::consume_keys(input, &[(key, modifiers)], 0);
        });
        if key == Key::Escape {
            cancel_capture(editor);
            return;
        }
        let no_modifiers = modifiers_are_empty(modifiers);
        if key == Key::Enter && no_modifiers && !editor.capture_strokes.is_empty() {
            finish_capture(editor, target, platform, registry);
            return;
        }
        if key == Key::Backspace && no_modifiers && editor.capture_strokes.is_empty() {
            clear_capture(editor, target, platform, registry);
            return;
        }
        let Some(stroke) = ShortcutStroke::of_press(key, modifiers) else {
            continue;
        };
        editor.capture_strokes.push(stroke);
        editor.capture_last_input_at = Some(ctx.input(|input| input.time));
        if editor.capture_strokes.len() == MAX_SHORTCUT_SEQUENCE_STROKES {
            finish_capture(editor, target, platform, registry);
            return;
        }
    }

    if editor.recording != Some(target) {
        return;
    }

    let timeout = editor
        .draft
        .as_ref()
        .expect("editor draft")
        .policies()
        .chord_timeout()
        .seconds();
    if let (Some(timeout), Some(last)) = (timeout, editor.capture_last_input_at) {
        let now = ctx.input(|input| input.time);
        if !editor.capture_strokes.is_empty() && now - last >= timeout {
            finish_capture(editor, target, platform, registry);
        } else {
            ctx.request_repaint_after(Duration::from_secs_f64((timeout - (now - last)).max(0.01)));
        }
    }
}

pub(super) fn finish_capture(
    editor: &mut ShortcutEditorState,
    target: ShortcutCaptureTarget,
    platform: CommandPlatform,
    registry: &Registry,
) {
    let strokes = std::mem::take(&mut editor.capture_strokes);
    let Ok(sequence) = ShortcutSequence::new(strokes) else {
        cancel_capture(editor);
        return;
    };
    if !sequence.reaches(platform) {
        cancel_capture(editor);
        editor.error_summary = Some(format!(
            "The browser keeps {sequence} for itself. Record another key."
        ));
        return;
    }
    // Where the key never reaches RSpice, the one bound there stays.
    let mut platforms = binding_platforms(
        editor.draft.as_ref().expect("editor draft"),
        target.command,
        target.slot,
        platform,
        registry,
    );
    platforms.retain(|platform| sequence.reaches(*platform));
    match editor.draft.as_mut().expect("editor draft").set_binding(
        registry,
        target.command,
        target.slot,
        platforms,
        Some(sequence),
    ) {
        Ok(()) => mark_editor_changed(editor, registry),
        Err(error) => {
            editor.error_summary = Some(format!(
                "Could not record {} for {}: {error}",
                target.slot.label(),
                registry.label(target.command)
            ))
        }
    }
    editor.recording = None;
    editor.capture_last_input_at = None;
}

pub(super) fn clear_capture(
    editor: &mut ShortcutEditorState,
    target: ShortcutCaptureTarget,
    platform: CommandPlatform,
    registry: &Registry,
) {
    let platforms = binding_platforms(
        editor.draft.as_ref().expect("editor draft"),
        target.command,
        target.slot,
        platform,
        registry,
    );
    match editor.draft.as_mut().expect("editor draft").set_binding(
        registry,
        target.command,
        target.slot,
        platforms,
        None,
    ) {
        Ok(()) => mark_editor_changed(editor, registry),
        Err(error) => editor.error_summary = Some(error.to_string()),
    }
    cancel_capture(editor);
}

pub(super) fn cancel_capture(editor: &mut ShortcutEditorState) {
    editor.recording = None;
    editor.capture_strokes.clear();
    editor.capture_last_input_at = None;
}

pub(super) fn modifiers_are_empty(modifiers: Modifiers) -> bool {
    !modifiers.alt
        && !modifiers.ctrl
        && !modifiers.shift
        && !modifiers.mac_cmd
        && !modifiers.command
}

/// The platforms whose key a reader on `here` changes in `slot`: `here` and
/// those that share its binding. Where the slot has no key here, those it has
/// none on; but on a desktop the alternate of a key the browser keeps is the
/// browser's, and stays so.
pub fn binding_platforms(
    profile: &ShortcutPreferences,
    command: CommandKey,
    slot: ShortcutBindingSlot,
    here: CommandPlatform,
    registry: &Registry,
) -> Vec<CommandPlatform> {
    let mut bindings = profile.resolved_bindings(registry, command);
    bindings.retain(|binding| binding.slot() == slot);
    if let Some(binding) = bindings.iter().find(|binding| binding.supports(here)) {
        return binding.platforms().to_vec();
    }
    let reserved = registry.primary_is_reserved_on(command, CommandPlatform::Browser);
    let mut platforms = match slot {
        ShortcutBindingSlot::Primary if reserved => vec![CommandPlatform::Desktop],
        ShortcutBindingSlot::Alternate if reserved => vec![
            CommandPlatform::Browser,
            CommandPlatform::Tablet,
            CommandPlatform::Phone,
        ],
        ShortcutBindingSlot::Primary | ShortcutBindingSlot::Alternate => {
            CommandPlatform::ALL.to_vec()
        }
    };
    if !platforms.contains(&here)
        && let Some(binding) = bindings.first()
    {
        return binding.platforms().to_vec();
    }
    platforms.retain(|platform| !bindings.iter().any(|binding| binding.supports(*platform)));
    platforms
}
