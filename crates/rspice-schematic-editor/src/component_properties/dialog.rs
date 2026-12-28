//! Component modal presentation with host-owned services and publication.

use super::evidence::evidence_pane;
use super::{
    ComponentEditorContext, ComponentPropertyDialogResult, ComponentPropertyDraft,
    InstanceIdentity, ParametersPane, PropertyBrowseRequest, render_component_parameters,
};
use egui::{Align, Layout, Ui};
use rspice_design::properties::SourceContractFinding;
use rspice_ui_kit::tokens::Tokens;
use rspice_ui_kit::widgets::{
    Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize,
};
use rspice_vocabulary::property::{PropertySheet, PropertyValue};
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, UiNumberLocale};

/// Live host inputs for one component dialog frame.
pub struct ComponentPropertyDialogView<'a> {
    pub component_name: Option<&'a str>,
    pub context: &'a ComponentEditorContext,
    pub sheet: &'a PropertySheet,
    pub advisories: &'a [SourceContractFinding],
    pub session_error: Option<String>,
    /// A failure that leaves the draft publishable, such as a data file that
    /// could not be attached: said over the footer, never disabling OK.
    pub notice: Option<String>,
    pub choose_model_open: bool,
    pub show_source_preview: bool,
    pub quantity_policy: QuantityPresentationPolicy,
    pub number_locale: UiNumberLocale,
    /// The instance parameters the bound model reads, when the host knows
    /// them, so the form offers the rows the inspector offers.
    pub model_reads: Option<&'a [&'a str]>,
    /// The document cannot be edited: every field is shown read-only, and
    /// the one button closes the editor.
    pub read_only: bool,
}

/// Services called at their original position within the component dialog.
pub trait ComponentPropertyServices {
    /// Resolve Browse after field edits and before painting its new hint.
    fn browse(&mut self, request: PropertyBrowseRequest<'_>, draft: &mut ComponentPropertyDraft);
    /// Paint the host's evaluated source after this frame's parameter edits.
    fn preview_source(&mut self, ui: &mut Ui, draft: &ComponentPropertyDraft);
}

/// The two-pane surface a source's parameters share with its waveform.
const DIALOG_SIZE: DialogSize = DialogSize::ComponentEditor;
/// A form alone: a content-height card, as tall as its fields, narrowed to
/// them. On the two-pane surface, which is always its full height, a
/// capacitor's four fields stood over hundreds of points of bare body.
const FORM_ALONE_SIZE: DialogSize = DialogSize::Transaction;

/// The dialog's title: the instance it edits, by the designator it had when
/// the editor opened, so renaming it in the form does not retitle the dialog
/// under the reader.
fn dialog_title(name: Option<&str>) -> String {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => format!("{name} properties"),
        None => "Instance properties".to_owned(),
    }
}

/// What a screen reader is told this dialog is for.
///
/// It is a parameter form: it edits no orientation, no display option, no
/// constraint and no review metadata, all of which the description used to
/// promise.
fn accessible_description(name: Option<&str>) -> String {
    match name {
        Some(name) => format!("Edit {name}'s parameters."),
        None => "Edit this instance's parameters.".to_owned(),
    }
}

/// Render one active component dialog and return a typed host action.
/// The host closes cancelled dialogs and publishes prepared edits after return.
pub fn render_component_property_dialog(
    ctx: &egui::Context,
    draft: &mut ComponentPropertyDraft,
    view: ComponentPropertyDialogView<'_>,
    services: &mut impl ComponentPropertyServices,
) -> ComponentPropertyDialogResult {
    let ComponentPropertyDialogView {
        component_name,
        context,
        sheet,
        advisories,
        session_error,
        notice,
        choose_model_open,
        show_source_preview,
        quantity_policy,
        number_locale,
        model_reads,
        read_only,
    } = view;
    let mut result = ComponentPropertyDialogResult::None;
    draft.sync_pwl_validation_error();
    let dirty = draft.has_modifications();
    let (footer_hint, footer_tone) = match session_error.clone() {
        // A read-only document is the state of the view, not a failure.
        _ if read_only => (
            Some("Read-only: the schematic cannot be edited here".to_owned()),
            DialogHintTone::Neutral,
        ),
        Some(error) => (Some(error), DialogHintTone::Error),
        None => match notice {
            Some(notice) => (Some(notice), DialogHintTone::Error),
            None => (
                dirty.then(|| "Unapplied changes".to_owned()),
                DialogHintTone::Neutral,
            ),
        },
    };

    let described = accessible_description(
        draft
            .get_value("name")
            .map(PropertyValue::display_string)
            .filter(|name| !name.trim().is_empty())
            .as_deref()
            .or(component_name),
    );
    let evidence = has_evidence(context, show_source_preview);
    let title = dialog_title(component_name);
    let mut dialog = Dialog::new(&title, if read_only { "Close" } else { "OK" })
        .description(&described)
        .size(if evidence {
            DIALOG_SIZE
        } else {
            FORM_ALONE_SIZE
        })
        .flush_body()
        .interaction_enabled(!choose_model_open)
        // A read-only form has no field to type into; its one button takes
        // the keys.
        .initial_focus(if read_only {
            DialogInitialFocus::Primary
        } else {
            DialogInitialFocus::BodyControl
        });
    dialog = if read_only {
        dialog
    } else {
        dialog
            .ghost("Cancel")
            .secondary("Apply")
            .secondary_enabled(dirty && draft.can_apply() && session_error.is_none())
            .primary_enabled(session_error.is_none() && (!dirty || draft.can_apply()))
    };
    if let Some(hint) = footer_hint.as_deref() {
        dialog = dialog.hint(hint).hint_tone(footer_tone);
    }
    // A form alone is as tall as its fields and scrolls with the dialog's
    // body; beside a source's waveform it holds one height, so the panes do
    // not jump as the waveform's sections open and close.
    dialog = if evidence {
        dialog.fixed_height(680.0).manual_body_scroll()
    } else {
        dialog
            .width_from_content(PARAMETERS_ONLY_WIDTH)
            .overlay_scrollbar()
    };
    let identity = InstanceIdentity {
        name: component_name,
        device: &context.subtitle,
        master: &context.library_cell,
    };
    let driven_by = context
        .stimulus
        .as_ref()
        .and_then(|stimulus| match &stimulus.follows {
            super::SourceFollows::Stimulus(name) => Some(super::DrivenBy::Stimulus(name.as_str())),
            super::SourceFollows::Missing => Some(super::DrivenBy::DeletedStimulus),
            super::SourceFollows::Nothing => None,
        });
    let alone = ParametersPane {
        identity,
        beside_another: false,
        model_reads,
        driven_by,
    };
    let beside = ParametersPane {
        identity,
        beside_another: true,
        model_reads,
        driven_by,
    };

    let mut side_action = ComponentPropertyDialogResult::None;
    let choice = dialog.show_with_initial_body_focus(ctx, |ui| {
        if read_only {
            ui.disable();
        }
        // With nothing to show beside them, the parameters are the whole body,
        // on the dialog's own surface, narrowed to them rather than one with a
        // pane that holds a divider and no content.
        if !evidence {
            return render_component_parameters(
                ui,
                draft,
                sheet,
                advisories,
                quantity_policy,
                number_locale,
                alone,
                &mut |request, draft| services.browse(request, draft),
            );
        }
        ui.painter().rect_filled(
            ui.available_rect_before_wrap(),
            0.0,
            Tokens::get(ui.ctx()).color.bg_panel,
        );
        let wide = ctx.content_rect().width() > 760.0;
        let first_parameter;
        if wide {
            let (left, divider, right) = split_across(ui.available_rect_before_wrap());
            let mut pane = ui.new_child(pane_builder(left));
            clip_to_pane(&mut pane);
            first_parameter = render_component_parameters(
                &mut pane,
                draft,
                sheet,
                advisories,
                quantity_policy,
                number_locale,
                beside,
                &mut |request, draft| services.browse(request, draft),
            );
            ui.painter()
                .rect_filled(divider, 0.0, Tokens::get(ui.ctx()).color.border);
            let mut pane = ui.new_child(pane_builder(right));
            clip_to_pane(&mut pane);
            evidence_pane(
                &mut pane,
                draft,
                context,
                show_source_preview,
                services,
                &mut side_action,
            );
            ui.advance_cursor_after_rect(ui.available_rect_before_wrap());
        } else {
            let (top, divider, bottom) = split_down(ui.available_rect_before_wrap());
            let mut pane = ui.new_child(pane_builder(top));
            clip_to_pane(&mut pane);
            first_parameter = render_component_parameters(
                &mut pane,
                draft,
                sheet,
                advisories,
                quantity_policy,
                number_locale,
                beside,
                &mut |request, draft| services.browse(request, draft),
            );
            ui.painter()
                .rect_filled(divider, 0.0, Tokens::get(ui.ctx()).color.border);
            let mut pane = ui.new_child(pane_builder(bottom));
            clip_to_pane(&mut pane);
            evidence_pane(
                &mut pane,
                draft,
                context,
                show_source_preview,
                services,
                &mut side_action,
            );
            ui.advance_cursor_after_rect(ui.available_rect_before_wrap());
        }
        first_parameter
    });

    let dirty_after_render = draft.has_modifications();
    if side_action != ComponentPropertyDialogResult::None {
        result = side_action;
    } else {
        match choice {
            DialogChoice::Primary if read_only => {
                result = ComponentPropertyDialogResult::Cancelled;
            }
            DialogChoice::Primary => {
                if !dirty_after_render {
                    result = ComponentPropertyDialogResult::Cancelled;
                } else if draft.prepare_commit(sheet) {
                    result = ComponentPropertyDialogResult::AppliedAndClose;
                }
            }
            DialogChoice::Secondary => {
                if dirty_after_render && draft.prepare_commit(sheet) {
                    result = ComponentPropertyDialogResult::Applied;
                }
            }
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                result = ComponentPropertyDialogResult::Cancelled;
            }
            DialogChoice::None => {}
        }
    }

    result
}

/// The rule between two panes, and the only space between them.
const PANE_RULE: f32 = 1.0;

/// How much of a side-by-side body the parameters take.
const PARAMETERS_SHARE: f32 = 1.1 / 2.1;

/// The narrowest the parameters pane is allowed to get beside the evidence.
const PARAMETERS_MINIMUM: f32 = 300.0;

/// How much of a stacked body the parameters take.
const STACKED_PARAMETERS_SHARE: f32 = 0.56;

/// The surface width of an editor that holds its parameters alone.
///
/// The parameters pane of the two-pane surface and the surface's border, less
/// what that pane spends and a form alone does not: four points more of side
/// inset on each side (the pane's band inset against the dialog title's) and
/// the gutter its scroll bar withholds, where the form alone floats its bar.
/// So a field is as wide in a resistor's editor as it is beside a source's
/// waveform. A form on the whole two-pane surface stretched its grid into
/// wells over 400 points wide, for values such as `1k`.
const PARAMETERS_ONLY_WIDTH: f32 = 440.0;

/// A body split into two panes and the rule between them.
///
/// Worked out from the body rather than laid out one pane after the other,
/// because a pane is a scroll area and a scroll area does not occupy the rect
/// it is given: with its bar visible it reports an outer rect of the content
/// *plus* the bar, so the pane after it starts that much further along. The
/// amount converges over the first frames as the bar settles, so the rule and
/// the second pane moved on every one of them, and the first pane's section
/// band — which spans the rect the pane was given — stopped 17 points short of
/// a rule that had been pushed away from it.
fn split_across(body: egui::Rect) -> (egui::Rect, egui::Rect, egui::Rect) {
    let width = ((body.width() - PANE_RULE) * PARAMETERS_SHARE).max(PARAMETERS_MINIMUM);
    let split = (body.left() + width).round();
    (
        egui::Rect::from_x_y_ranges(body.left()..=split, body.y_range()),
        egui::Rect::from_x_y_ranges(split..=split + PANE_RULE, body.y_range()),
        egui::Rect::from_x_y_ranges(split + PANE_RULE..=body.right(), body.y_range()),
    )
}

/// [`split_across`] for a body too narrow to hold the panes side by side.
fn split_down(body: egui::Rect) -> (egui::Rect, egui::Rect, egui::Rect) {
    let height = ((body.height() - PANE_RULE) * STACKED_PARAMETERS_SHARE).max(1.0);
    let split = (body.top() + height).round();
    (
        egui::Rect::from_x_y_ranges(body.x_range(), body.top()..=split),
        egui::Rect::from_x_y_ranges(body.x_range(), split..=split + PANE_RULE),
        egui::Rect::from_x_y_ranges(body.x_range(), split + PANE_RULE..=body.bottom()),
    )
}

/// A pane laid out at the rect the split gave it.
fn pane_builder(rect: egui::Rect) -> egui::UiBuilder {
    egui::UiBuilder::new()
        .max_rect(rect)
        .layout(Layout::top_down(Align::Min))
}

/// Confine a pane's painting to the rectangle it was allocated.
///
/// A pane's own rect is the only honest answer to "how wide is this surface",
/// and the section bands inside it need that answer: without it the band has
/// to guess how much of the scroll area's reserved gutter to reach into, and a
/// guess is either a notch beside every title or a bar painted out past the
/// dialog's border. The rasterizer hides the second case, because it clips a
/// dialog to the canvas; the running editor does not.
fn clip_to_pane(ui: &mut Ui) {
    ui.set_clip_rect(ui.clip_rect().intersect(ui.max_rect()));
}

/// Whether this component has anything to show beside its parameters.
///
/// Only a source does: its waveform, and the library verbs that act on the
/// card it carries. Everything else is a parameter form and nothing else, as
/// Virtuoso's Edit Object Properties and ADS's component dialog are. What the
/// pane used to hold beside them — the model binding, the operating point and
/// the terminal table — is the design inspector's, which this modal covers
/// while it is open.
///
/// `show_source_preview` is part of the question and not a duplicate of the
/// stimulus context, even though the host derives both from the same kind: the
/// evidence pane is what calls the preview service, so a source whose
/// provenance failed to resolve would otherwise lose its waveform rather than
/// its provenance line.
fn has_evidence(context: &ComponentEditorContext, show_source_preview: bool) -> bool {
    show_source_preview || context.stimulus.is_some()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use rspice_design::properties::{PropertyCatalog, component::collect_properties_with_sheet};
    use rspice_design::schematic::component::Component;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design_model::Point;
    use rspice_ui_kit::raster::HeadlessContext as _;

    struct NoServices;

    impl ComponentPropertyServices for NoServices {
        fn browse(&mut self, _: PropertyBrowseRequest<'_>, _: &mut ComponentPropertyDraft) {}
        fn preview_source(&mut self, _: &mut Ui, _: &ComponentPropertyDraft) {}
    }

    /// Scroll a source's editor to its advanced head, as a reader has to, and
    /// press it. Returns whether the section is open afterwards, and whether
    /// its last field is on screen.
    fn press_the_advanced_head() -> (bool, bool) {
        let kind = ComponentType::VoltageSourceSin;
        let catalog = PropertyCatalog::new();
        let sheet = catalog.get(kind).expect("catalog sheet").clone();
        let component = Component::new(1, kind, Point::origin());
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(
            kind,
            &sheet,
            collect_properties_with_sheet(&component, Some(&sheet)),
        );
        let context = ComponentEditorContext::default();
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut run = |events: Vec<egui::Event>| {
            ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100.0, 760.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    render_component_property_dialog(
                        ui.ctx(),
                        &mut draft,
                        ComponentPropertyDialogView {
                            component_name: Some("V1"),
                            context: &context,
                            sheet: &sheet,
                            advisories: &[],
                            session_error: None,
                            notice: None,
                            choose_model_open: false,
                            show_source_preview: true,
                            quantity_policy: QuantityPresentationPolicy::default(),
                            number_locale: UiNumberLocale::default(),
                            model_reads: None,
                            read_only: false,
                        },
                        &mut NoServices,
                    );
                },
            )
            .shapes
        };
        let find = |shapes: &[egui::epaint::ClippedShape], wanted: &str| {
            shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == wanted => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
        };
        drop(run(Vec::new()));
        let mut shapes = run(Vec::new());
        // Far enough that the head is clear of the footer, and no further: a
        // head pressed at the foot of the pane opens onto fields out of sight.
        for _ in 0..20 {
            if find(&shapes, "Advanced").is_some_and(|at| at.y < 560.0) {
                break;
            }
            shapes = run(vec![
                egui::Event::PointerMoved(egui::pos2(300.0, 400.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -40.0),
                    modifiers: egui::Modifiers::default(),
                    phase: egui::TouchPhase::Move,
                },
            ]);
        }
        // The wheel's own easing finishes before the reader presses.
        for _ in 0..30 {
            shapes = run(Vec::new());
        }
        let at = find(&shapes, "Advanced").expect("the head scrolls into view");
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        drop(run(vec![
            egui::Event::PointerMoved(at),
            button(true),
            button(false),
        ]));
        // Time for the scroll it asked for to land.
        for _ in 0..60 {
            shapes = run(Vec::new());
        }
        (
            draft.show_advanced,
            find(&shapes, "Distortion F2 phase").is_some(),
        )
    }

    /// Pressing the advanced head opens it and brings what it opened into
    /// view; the fields would otherwise open below the pane's foot, and the
    /// press look like it had done nothing.
    #[test]
    fn pressing_the_advanced_head_opens_it_onto_its_fields() {
        assert_eq!(press_the_advanced_head(), (true, true));
    }

    /// A cell of a PWL table is typed into where it stands, and Enter writes
    /// it into the points and goes on down the table, as in the Stimulus
    /// Library; it is not the dialog's OK, which would close the editor over
    /// the next cell the reader meant to type into.
    #[test]
    fn enter_in_a_points_cell_writes_it_and_keeps_the_editor_open() {
        let kind = ComponentType::ElectronicLoad;
        let catalog = PropertyCatalog::new();
        let sheet = catalog.get(kind).expect("catalog sheet").clone();
        let mut component = Component::new(1, kind, Point::origin());
        component.params = "mode=CP function=PWL pwl_data=\"0 0 1m 10 3m 10\"".to_owned();
        let mut draft = ComponentPropertyDraft::default();
        draft.reset(
            kind,
            &sheet,
            collect_properties_with_sheet(&component, Some(&sheet)),
        );
        let context = ComponentEditorContext::default();
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut results = Vec::new();
        let mut run = |events: Vec<egui::Event>| {
            let mut result = ComponentPropertyDialogResult::None;
            let shapes = ctx
                .run_headless(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1100.0, 900.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        result = render_component_property_dialog(
                            ui.ctx(),
                            &mut draft,
                            ComponentPropertyDialogView {
                                component_name: Some("I1"),
                                context: &context,
                                sheet: &sheet,
                                advisories: &[],
                                session_error: None,
                                notice: None,
                                choose_model_open: false,
                                show_source_preview: false,
                                quantity_policy: QuantityPresentationPolicy::default(),
                                number_locale: UiNumberLocale::default(),
                                model_reads: None,
                                read_only: false,
                            },
                            &mut NoServices,
                        );
                    },
                )
                .shapes;
            results.push(result);
            shapes
        };
        let find = |shapes: &[egui::epaint::ClippedShape], wanted: &str| {
            shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == wanted => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
        };
        drop(run(Vec::new()));
        let mut shapes = run(Vec::new());
        for _ in 0..30 {
            if find(&shapes, "1m").is_some_and(|at| at.y < 640.0) {
                break;
            }
            shapes = run(vec![
                egui::Event::PointerMoved(egui::pos2(550.0, 400.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -40.0),
                    modifiers: egui::Modifiers::default(),
                    phase: egui::TouchPhase::Move,
                },
            ]);
        }
        for _ in 0..30 {
            shapes = run(Vec::new());
        }
        let cell = find(&shapes, "1m").expect("the second point's time is in view");
        let button = |pressed| egui::Event::PointerButton {
            pos: cell,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        drop(run(vec![egui::Event::PointerMoved(cell), button(true)]));
        drop(run(vec![button(false)]));
        for _ in 0..3 {
            drop(run(Vec::new()));
        }
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        drop(run(vec![key(egui::Key::A, egui::Modifiers::COMMAND)]));
        drop(run(vec![egui::Event::Text("2m".to_owned())]));
        drop(run(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]));
        for _ in 0..3 {
            drop(run(Vec::new()));
        }

        assert!(
            results
                .iter()
                .all(|result| *result == ComponentPropertyDialogResult::None),
            "{results:?}"
        );
        assert_eq!(
            draft
                .get_value("pwl_data")
                .map(PropertyValue::display_string),
            Some("0 0 2m 10 3m 10".to_owned())
        );
    }
}
