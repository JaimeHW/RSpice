//! Context-menu presentation and source-bound input requests, for the
//! schematic canvas and any other canvas whose binding and commands fit it.

use super::pick_chooser::{ChooserRow, MAX_ROWS, kind_label};
use super::pointer_target::PointerTarget;
use super::selection_drag::target_is_selected;
use crate::{requests::EditorRequestSource, session::tool::Tool};
use egui::{
    Align2, Color32, Context, CornerRadius, Frame, Key, Modifiers, Popup, Rect, RectAlign,
    Response, Sense, Shadow, Stroke, StrokeKind, Ui, WidgetInfo, WidgetType, pos2, vec2,
};
use rspice_design::schematic::select_same::SameCriterion;
use rspice_design::schematic::selection::Selection;
use rspice_design_model::Point;
use rspice_ui_kit::{
    panels::WorkbenchIcon,
    theme::{self, FontWeight},
    tokens::{self, Tokens},
    widgets::MenuRowReason,
};

const DESKTOP_WIDTH: f32 = 286.0;
/// From the window's edges to a menu's, which is as tall as its rows up to
/// the window's height less these.
const DESKTOP_VIEWPORT_INSET: f32 = 6.0;
/// Every row's height, under a pointer or a finger: a menu a long press
/// opens is as dense as one a right-click opens.
const ROW_HEIGHT: f32 = tokens::MENU_ROW_HEIGHT;
const DESKTOP_RADIUS: u8 = 3;
/// The widest a menu a long press opens grows, about the width iPadOS gives
/// a context menu; one whose rows need less is as wide as they need.
const TOUCH_MAX_WIDTH: f32 = 280.0;
const TOUCH_VIEWPORT_INSET: f32 = 8.0;
const TOUCH_MAX_HEIGHT: f32 = 560.0;
const TOUCH_VIEWPORT_FRACTION: f32 = 0.70;
const TOUCH_RADIUS: u8 = 7;
/// A fingertip's breadth. A menu a long press opens keeps this much of the
/// screen around the press clear, so the finger hides none of it.
const FINGERTIP: f32 = 44.0;
/// The air between a touch menu and the finger and object it stays clear of.
const TOUCH_MENU_GAP: f32 = 8.0;
const HEADER_HEIGHT: f32 = 47.0;
/// From the header's sides to its words.
const HEADER_INSET: f32 = 10.0;
const SEPARATOR_HEIGHT: f32 = tokens::MENU_SEPARATOR_HEIGHT;
const ICON_SIDE: f32 = 17.0;
const ROW_HORIZONTAL_PADDING: f32 = 7.0;
const ICON_LABEL_GAP: f32 = 7.0;
const SURFACE_BORDER_WIDTH: f32 = 2.0;
const KEYBOARD_ANCHOR_OFFSET: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextInvocation {
    Pointer,
    Keyboard,
    Touch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    Properties,
    Rotate,
    Mirror,
    MirrorVertical,
    UseStimulus,
    MakeLocalCopy,
    SaveStimulus,
    OpenStimulusDefinition,
    Cut,
    Copy,
    /// Paste the clipboard where the menu was opened.
    Paste,
    Duplicate,
    Delete,
    DescendHierarchy,
    /// Keep every signal inside the instance when a run saves, or stop: a
    /// check row.
    SaveEveryLevelInside,
    /// Skip the instance when a run saves, or stop: a check row.
    SkipWhenSaving,
    /// A Verilog-A instance's master is a module, not a schematic, and has no
    /// occurrences to descend into: this opens the cell view instead.
    OpenVerilogAView,
    /// Edit the instance's symbol master where the instance stands.
    EditSymbolInPlace,
    /// The empty canvas's verb in the instance-master slot.
    NewVerilogADevice,
    UpdateInstanceInterface,
    /// Every stale instance of the drawing, in one step.
    UpdateAllInstanceInterfaces,
    ReplaceInstance,
    CreateHierarchy,
    /// Make the cell's symbol from its schematic, as the Design menu does.
    CreateSymbolFromSchematic,
    /// Show the sheet's properties in the inspector.
    SheetProperties,
    FitContent,
    ShowInNetlist,
    Probe,
    /// Probe the voltage at a pin, whose click probes the current into it.
    ProbeVoltage,
    OperatingPoint,
    /// Open the card beside the part that sweeps its value over several
    /// values by the run set, leaving the drawing's value as it is.
    SweepValue,
    /// Make this one of the objects under a long press the selection: the
    /// overlapping-object chooser, on a finger (D1 section 9).
    Choose(PointerTarget),
    /// Turn the menu to its Arrange page. A phone has no menu bar, so the
    /// canvas menu is where its Arrange commands are.
    Arrange,
    /// A command on the Arrange page.
    ArrangeCommand(ArrangeAction),
    /// Turn the menu to its Select same page: the ways the object the menu
    /// was opened on can be matched.
    SelectSame,
    /// Select every object on the sheet that is the same as the one the
    /// menu was opened on, by one criterion.
    SelectSameBy(SameCriterion),
    /// List in Find every object of the design that is the same as the one
    /// the menu was opened on.
    FindSameInDesign,
    /// Round the selected resistors, capacitors and inductors to the
    /// project's preferred-number series.
    SnapToStandardValue,
    /// Return the selected parts' moved names and values to where the
    /// layout places them.
    ResetLabelPosition,
    /// Arm the zoom box: the next drag frames the view. A finger has no
    /// Z key.
    ZoomBox,
    /// Open the component shelf to place an instance.
    PlaceInstance,
    /// Arm the wire tool.
    PlaceWire,
    /// Arm the net-label tool.
    PlaceLabel,
    /// Open the text and note form.
    PlaceText,
    /// End the wire or bus being drawn where it stands, as Enter does.
    FinishRoute,
    /// Take back the route's last point, as Backspace does.
    RemoveRoutePoint,
    /// Let go of the route, as Escape does.
    CancelRoute,
    /// Start a wire where the menu was opened on a wire, a junction or a
    /// pin end.
    DrawWireFromHere,
    /// Name the net where the menu was opened, with a label there.
    NameNet,
    /// Light the net of the wire or label the menu was opened on.
    HighlightNet,
    /// Mark the pin whose end the menu was opened on as meant to stay open,
    /// or clear its mark.
    NoConnection,
    /// Leave the selected parts out of simulation, or put them back: a check
    /// row.
    ExcludeFromSimulation,
    /// Turn the menu to its Model page: Choose model…, and Edit model… and
    /// Show in Models where a model file holds the part's model.
    Model,
    /// Open Choose model… for the part, or the selected parts of one kind:
    /// the parts table, filtered to the models that fit them.
    ChooseModel,
    /// Edit the part's model in the Models workspace's editor, whose Back
    /// returns to the design.
    EditModel,
    /// Show the part's model on the Models page.
    ShowInModels,
}

/// The Arrange page's commands, in the Design menu's order: turn and flip,
/// line up, space out, put back on the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangeAction {
    RotateClockwise,
    RotateCounterClockwise,
    MirrorHorizontal,
    MirrorVertical,
    AlignLeft,
    AlignCenter,
    AlignRight,
    AlignTop,
    AlignMiddle,
    AlignBottom,
    DistributeHorizontal,
    DistributeVertical,
    SnapToGrid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextIcon {
    Sliders,
    Rotate,
    Mirror,
    MirrorVertical,
    Copy,
    /// Duplicate, as the toolbar's Duplicate button draws it.
    Duplicate,
    Trash,
    /// Descend, as the toolbar's Descend button draws it.
    Descend,
    Fit,
    Probe,
    /// The chosen object among those under a long press.
    Check,
    /// The Arrange page's way back to the menu.
    Back,
    Grid,
    Instance,
    Wire,
    Label,
    Text,
    /// The symbol editor's drawing tools, as its toolbar draws them.
    SymbolPin,
    Line,
    Rectangle,
    Circle,
    Arc,
    Polygon,
    /// Let go of what is being drawn.
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextTarget {
    Component(u64),
    /// The end of one of part `0`'s pins, where a wire or a label starts.
    Pin(u64),
    Wire(u64),
    Canvas,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuBinding {
    pub source: EditorRequestSource,
    pub selection: Selection,
    pub tool: Tool,
    pub target: ContextTarget,
    pub click_pos: Point,
}

/// What a menu was opened against. A menu whose binding no longer holds is
/// closed rather than acted on.
pub trait MenuBinding: Clone + PartialEq + Send + Sync + 'static {
    /// What the header and the menu's accessible name call what it acts on.
    fn title(&self) -> &'static str;

    /// Whether the selection the menu was opened on holds `target`, which
    /// marks that row among a long press's choices.
    fn holds(&self, _target: PointerTarget) -> bool {
        false
    }
}

impl MenuBinding for ContextMenuBinding {
    fn title(&self) -> &'static str {
        "Schematic selection"
    }

    fn holds(&self, target: PointerTarget) -> bool {
        target_is_selected(&self.selection, target)
    }
}

/// What a menu row runs, as the surface needs to know it: whether the row
/// turns the menu to one of its pages instead, and what choosing one of the
/// objects under a long press asks for.
pub trait MenuAction: Copy + PartialEq {
    fn turns_page(self) -> bool {
        false
    }

    fn choose(_target: PointerTarget) -> Option<Self> {
        None
    }
}

impl MenuAction for ContextAction {
    fn turns_page(self) -> bool {
        matches!(self, Self::Arrange | Self::SelectSame | Self::Model)
    }

    fn choose(target: PointerTarget) -> Option<Self> {
        Some(Self::Choose(target))
    }
}

#[derive(Debug, Clone)]
pub struct ContextMenuRequest<B = ContextMenuBinding, A = ContextAction> {
    pub binding: B,
    pub action: A,
}

#[derive(Debug, Clone)]
pub struct ContextCommand<A = ContextAction> {
    pub action: A,
    /// The glyph of the toolbar button that runs the same command; a row
    /// with no such button draws none, as the menu bar's rows do.
    pub icon: Option<ContextIcon>,
    pub label: &'static str,
    pub shortcut: String,
    pub enabled: bool,
    pub disabled_reason: &'static str,
    /// Whether the setting the row turns on and off is on; `None` for a row
    /// that runs a command.
    pub checked: Option<bool>,
}

/// Shared row/separator structure for app command bindings and resolved display rows.
#[derive(Debug, Clone, Copy)]
pub enum ContextEntry<T = ContextCommand> {
    Command(T),
    Separator,
}

#[derive(Debug, Clone)]
pub struct ContextMenuView<B = ContextMenuBinding, A = ContextAction> {
    pub binding: B,
    /// What the menu acts on, named in its header. A bare canvas has nothing
    /// to name, and its menu goes without one.
    pub summary: Option<String>,
    pub entries: Vec<ContextEntry<ContextCommand<A>>>,
    /// The objects a long press landed on, in pick order, when two or more
    /// did. They head the menu, so a finger can take the one underneath.
    pub choices: Vec<ChooserRow>,
    /// The pages rows turn the menu to, each under the action of the row
    /// that turns to it: the Arrange page, the Select same page.
    pub pages: Vec<MenuPage<A>>,
}

/// A page of a menu, and the action of the row that turns the menu to it.
pub type MenuPage<A = ContextAction> = (A, Vec<ContextEntry<ContextCommand<A>>>);

impl<B, A> ContextMenuView<B, A> {
    /// The rows and rules the menu shows: the choices and the entries, or
    /// on a page its Back row and its commands.
    fn shape(&self, page: Option<usize>) -> Vec<ContextEntry<()>> {
        let (heading, entries) = match page.and_then(|page| self.pages.get(page)) {
            Some((_, entries)) => (1, entries),
            None => (self.choices.len().min(MAX_ROWS), &self.entries),
        };
        std::iter::repeat_n(ContextEntry::Command(()), heading)
            .chain((heading > 0).then_some(ContextEntry::Separator))
            .chain(entries.iter().map(|entry| match entry {
                ContextEntry::Command(_) => ContextEntry::Command(()),
                ContextEntry::Separator => ContextEntry::Separator,
            }))
            .collect()
    }
}

fn page_id() -> egui::Id {
    egui::Id::new("rspice.schematic.context_menu.page")
}

/// Which of its pages the open menu shows, if it shows one.
fn open_page<B, A>(ctx: &Context, view: &ContextMenuView<B, A>) -> Option<usize> {
    ctx.data(|data| data.get_temp::<usize>(page_id()))
        .filter(|page| *page < view.pages.len())
}

/// Turn the menu to one of its pages or back, with the page's first row
/// focused for the keyboard.
fn turn_page(ctx: &Context, page: Option<usize>) {
    ctx.data_mut(|data| {
        match page {
            Some(page) => {
                data.insert_temp(page_id(), page);
            }
            None => data.remove::<usize>(page_id()),
        }
        data.insert_temp(page_id().with("focus"), true);
    });
    ctx.request_repaint();
}

#[derive(Debug, Clone, Copy)]
pub struct ContextMenuOpening {
    pub secondary_clicked: bool,
    pub keyboard_open: bool,
    pub was_open: bool,
}

impl ContextMenuOpening {
    pub fn needs_contents(self) -> bool {
        self.was_open || self.secondary_clicked || self.keyboard_open
    }
}

pub fn opening(response: &Response, browser_keyboard_open: bool) -> ContextMenuOpening {
    ContextMenuOpening {
        // A right click beside a drag of the left button is no question about
        // what lies there. A finger held still is down, and is one.
        secondary_clicked: response.secondary_clicked()
            && (response.long_touched()
                || !response.ctx.input(|input| input.pointer.primary_down())),
        keyboard_open: (response.has_focus()
            && response
                .ctx
                .input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::F10)))
            || browser_keyboard_open,
        was_open: Popup::is_id_open(&response.ctx, Popup::default_response_id(response)),
    }
}

#[derive(Debug)]
pub struct ContextMenuOutput<B = ContextMenuBinding, A = ContextAction> {
    pub request: Option<ContextMenuRequest<B, A>>,
    pub open: bool,
}

impl<B, A> Default for ContextMenuOutput<B, A> {
    fn default() -> Self {
        Self {
            request: None,
            open: false,
        }
    }
}

/// Close the menu `response` opens, forgetting the binding `B` it was
/// opened against.
pub fn close<B: MenuBinding>(response: &Response) {
    let popup_id = Popup::default_response_id(response);
    Popup::close_id(&response.ctx, popup_id);
    response.ctx.data_mut(|data| {
        data.remove::<ContextInvocation>(popup_id.with("invocation"));
        data.remove::<egui::Pos2>(popup_id.with("surface-anchor"));
        data.remove::<Rect>(popup_id.with("pressed"));
        data.remove::<B>(popup_id.with("source"));
        data.remove::<usize>(page_id());
        data.remove::<bool>(page_id().with("focus"));
    });
}

/// Open, draw and answer the menu `response` opens. `anchor` is where the
/// pointer opened it, or for a menu opened from the keyboard where what it
/// acts on stands; `pressed` is the screen bounds of what a long press landed
/// on, which a menu opened by touch keeps clear of.
pub fn show<B: MenuBinding, A: MenuAction>(
    response: &Response,
    opening: ContextMenuOpening,
    anchor: Option<egui::Pos2>,
    pressed: Option<Rect>,
    view: &ContextMenuView<B, A>,
) -> ContextMenuOutput<B, A> {
    let ctx = &response.ctx;
    let popup_id = Popup::default_response_id(response);
    let invocation_id = popup_id.with("invocation");
    let surface_anchor_id = popup_id.with("surface-anchor");
    let pressed_id = popup_id.with("pressed");
    let source_id = popup_id.with("source");
    let opened_this_frame = opening.secondary_clicked || opening.keyboard_open;
    if opened_this_frame {
        ctx.data_mut(|data| {
            data.insert_temp(source_id, view.binding.clone());
            data.remove::<usize>(page_id());
        });
        if opening.secondary_clicked {
            if let Some(anchor) = anchor {
                let invocation = if response.long_touched() {
                    ContextInvocation::Touch
                } else {
                    ContextInvocation::Pointer
                };
                ctx.data_mut(|data| {
                    data.insert_temp(invocation_id, invocation);
                    data.insert_temp(surface_anchor_id, anchor);
                    match pressed {
                        Some(pressed) => {
                            data.insert_temp(pressed_id, pressed);
                        }
                        None => data.remove::<Rect>(pressed_id),
                    }
                });
            }
        } else {
            ctx.data_mut(|data| {
                data.insert_temp(invocation_id, ContextInvocation::Keyboard);
                data.insert_temp(
                    surface_anchor_id,
                    anchor.unwrap_or_else(|| keyboard_surface_anchor(response.rect)),
                );
            });
        }
    } else if ctx.data(|data| data.get_temp::<B>(source_id)).as_ref() != Some(&view.binding) {
        close::<B>(response);
        return ContextMenuOutput::default();
    }
    let mut request = None;
    let invocation = ctx
        .data(|data| data.get_temp::<ContextInvocation>(invocation_id))
        .unwrap_or(ContextInvocation::Pointer);
    let page = open_page(ctx, view);
    let mut geometry = SurfaceGeometry {
        header: if view.summary.is_some() {
            HEADER_HEIGHT
        } else {
            0.0
        },
        ..SurfaceGeometry::resolve(ctx, invocation, &view.shape(page))
    };
    // A menu a long press opens is as wide as its rows need, up to its
    // cap, as iPadOS sizes a context menu; a pointer's keeps its width.
    if invocation == ContextInvocation::Touch {
        geometry.width = geometry.width.min(touch_menu_width(ctx, view, page));
    }
    let t = Tokens::get(ctx);
    let frame = Frame::new()
        .fill(t.color.bg_elevated)
        .stroke(Stroke::new(1.0, t.color.border_strong))
        .corner_radius(CornerRadius::same(geometry.radius))
        .shadow(context_shadow(&t));

    // Every row that acts closes the menu itself. A click on a row that
    // turns a page, or on Back, turns the page instead, and a click on a disabled row or the
    // header does nothing, so only a click outside dismisses the menu.
    let mut popup = rspice_ui_kit::widgets::context_menu_popup(response)
        .id(popup_id)
        .width(geometry.width)
        .frame(frame)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    if opening.keyboard_open {
        popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
    }
    match invocation {
        ContextInvocation::Pointer | ContextInvocation::Keyboard => {
            if let Some(requested) = ctx.data(|data| data.get_temp::<egui::Pos2>(surface_anchor_id))
            {
                let anchor = clamp_desktop_surface_origin(ctx.content_rect(), requested, geometry);
                popup = popup
                    .at_position(anchor)
                    .align(RectAlign::BOTTOM_START)
                    .align_alternatives(&[]);
            }
        }
        ContextInvocation::Touch => {
            if let Some(press) = ctx.data(|data| data.get_temp::<egui::Pos2>(surface_anchor_id)) {
                let origin = touch_surface_origin(
                    ctx.content_rect(),
                    press,
                    ctx.data(|data| data.get_temp::<Rect>(pressed_id)),
                    vec2(geometry.width, geometry.outer_height()),
                );
                popup = popup
                    .at_position(origin)
                    .align(RectAlign::BOTTOM_START)
                    .align_alternatives(&[]);
            }
        }
    }

    let restore_focus = opening.was_open && ctx.input(|input| input.key_pressed(Key::Escape));
    let popup_response = popup.show(|ui| {
        let content_width = (geometry.width - 2.0).max(1.0);
        ui.set_min_width(content_width);
        ui.set_max_width(content_width);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);

        // As tall as the page's rows, scrolling only where the window is
        // shorter. Each page scrolls on its own, so a turned page opens at
        // its top. The frame draws its border outside the rows.
        rspice_ui_kit::widgets::menu_scroll_area(
            geometry.outer_height() - SURFACE_BORDER_WIDTH,
            geometry.max_height - SURFACE_BORDER_WIDTH,
        )
        .id_salt(popup_id.with(("scroll", page)))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_min_width(content_width);
            ui.set_max_width(content_width);
            request = render_context_contents(ui, view, opened_this_frame);
        });
    });
    if let Some(popup_response) = &popup_response {
        ctx.accesskit_node_builder(popup_response.response.id, |node| {
            node.set_role(egui::accesskit::Role::Menu);
            node.set_label(view.binding.title());
        });
    }

    if restore_focus {
        response.request_focus();
    }
    let open = Popup::is_id_open(ctx, popup_id);
    if !open {
        close::<B>(response);
    }
    ContextMenuOutput { request, open }
}

#[derive(Clone)]
struct ContextRow {
    response: Response,
    enabled: bool,
}

pub fn render_context_contents<B: MenuBinding, A: MenuAction>(
    ui: &mut Ui,
    view: &ContextMenuView<B, A>,
    focus_first: bool,
) -> Option<ContextMenuRequest<B, A>> {
    if let Some(summary) = &view.summary {
        menu_header(ui, view.binding.title(), summary);
    }

    let mut rows = Vec::with_capacity(16);
    let mut keyboard_or_pointer_action = None;
    // A page turned on the last frame focuses its first row on this one.
    let page_turned = ui.ctx().data_mut(|data| {
        data.remove_temp::<bool>(page_id().with("focus"))
            .unwrap_or(false)
    });
    let page = open_page(ui.ctx(), view).and_then(|page| view.pages.get(page));
    let choices = if page.is_some() {
        &[][..]
    } else {
        &view.choices[..]
    };
    if page.is_some() {
        let response = ui
            .push_id("schematic-context-back", |ui| {
                menu_item(
                    ui,
                    MenuItem {
                        icon: Some(ContextIcon::Back),
                        label: "Back",
                        shortcut: "",
                        checked: None,
                    },
                    true,
                    "",
                )
            })
            .inner;
        if menu_row_keyboard_activated(ui, &response) || response.clicked() {
            turn_page(ui.ctx(), None);
        }
        rows.push(ContextRow {
            response,
            enabled: true,
        });
        rspice_ui_kit::widgets::menu_separator(ui);
    }
    for (index, choice) in choices.iter().take(MAX_ROWS).enumerate() {
        let selected = view.binding.holds(choice.target);
        let response = ui
            .push_id(("schematic-context-choice", index), |ui| {
                choice_item(ui, choice, selected)
            })
            .inner;
        let activated = menu_row_keyboard_activated(ui, &response) || response.clicked();
        rows.push(ContextRow {
            response,
            enabled: true,
        });
        if activated && keyboard_or_pointer_action.is_none() {
            keyboard_or_pointer_action = A::choose(choice.target);
        }
    }
    if !choices.is_empty() {
        rspice_ui_kit::widgets::menu_separator(ui);
    }
    let entries = page.map_or(&view.entries, |(_, entries)| entries);
    for entry in entries {
        match entry {
            ContextEntry::Separator => rspice_ui_kit::widgets::menu_separator(ui),
            ContextEntry::Command(command) => {
                let enabled = command.enabled;
                let reason = command.disabled_reason;
                let shortcut = &command.shortcut;
                let response = ui
                    .push_id(("schematic-context-command", command.label), |ui| {
                        menu_item(
                            ui,
                            MenuItem {
                                icon: command.icon,
                                label: command.label,
                                shortcut,
                                checked: command.checked,
                            },
                            enabled,
                            reason,
                        )
                    })
                    .inner;
                // A row that turns the menu to a page of its own says so at
                // its end, as a menu bar row that opens a submenu does.
                if command.action.turns_page() {
                    paint_page_chevron(ui, response.rect, enabled);
                }
                // Consume a focused Enter/Space before consulting the egui
                // click synthesis. If `clicked` is checked first, the
                // short-circuit can execute the command while leaving the
                // same key event available to the canvas behind the menu. A
                // greyed row takes the key too, and does nothing with it.
                let keyed = menu_row_keyboard_activated(ui, &response);
                let activated = enabled && (keyed || response.clicked());
                rows.push(ContextRow { response, enabled });
                if activated && command.action.turns_page() {
                    // A page turn, not a command: the menu stays open.
                    let page = view
                        .pages
                        .iter()
                        .position(|(action, _)| *action == command.action);
                    turn_page(ui.ctx(), page);
                } else if activated && keyboard_or_pointer_action.is_none() {
                    keyboard_or_pointer_action = Some(command.action);
                }
            }
        }
    }
    manage_menu_focus(ui, &rows, focus_first || page_turned);
    keyboard_or_pointer_action.map(|action| {
        ui.close();
        ContextMenuRequest {
            binding: view.binding.clone(),
            action,
        }
    })
}

fn keyboard_surface_anchor(trigger: Rect) -> egui::Pos2 {
    pos2(
        trigger.left() + KEYBOARD_ANCHOR_OFFSET.min(trigger.width() * 0.5),
        trigger.top() + KEYBOARD_ANCHOR_OFFSET.min(trigger.height() * 0.5),
    )
}

fn clamp_desktop_surface_origin(
    screen: Rect,
    requested: egui::Pos2,
    geometry: SurfaceGeometry,
) -> egui::Pos2 {
    let min_x = screen.left() + DESKTOP_VIEWPORT_INSET;
    let min_y = screen.top() + DESKTOP_VIEWPORT_INSET;
    let max_x = (screen.right() - geometry.width - DESKTOP_VIEWPORT_INSET).max(min_x);
    let max_y = (screen.bottom() - geometry.outer_height() - DESKTOP_VIEWPORT_INSET).max(min_y);
    pos2(
        requested.x.clamp(min_x, max_x),
        requested.y.clamp(min_y, max_y),
    )
}

/// Where a menu a long press opened goes: beside the press, clear of the
/// finger and of `pressed`, what the press landed on, as iPadOS places a
/// context menu off the finger. The right is tried first, then the left,
/// below and above; where no side has room, the side with the most.
fn touch_surface_origin(
    screen: Rect,
    press: egui::Pos2,
    pressed: Option<Rect>,
    size: egui::Vec2,
) -> egui::Pos2 {
    let finger = Rect::from_center_size(press, egui::Vec2::splat(FINGERTIP));
    let clear = pressed
        .map_or(finger, |pressed| pressed.union(finger))
        .expand(TOUCH_MENU_GAP);
    let room = screen.shrink(TOUCH_VIEWPORT_INSET);
    let x_max = (room.right() - size.x).max(room.left());
    let y_max = (room.bottom() - size.y).max(room.top());
    let beside = clear.top().clamp(room.top(), y_max);
    let across = (press.x - size.x * 0.5).clamp(room.left(), x_max);
    // Each side's origin, and the room left over once the menu is there.
    let sides = [
        (
            pos2(clear.right(), beside),
            room.right() - clear.right() - size.x,
        ),
        (
            pos2(clear.left() - size.x, beside),
            clear.left() - size.x - room.left(),
        ),
        (
            pos2(across, clear.bottom()),
            room.bottom() - clear.bottom() - size.y,
        ),
        (
            pos2(across, clear.top() - size.y),
            clear.top() - size.y - room.top(),
        ),
    ];
    let (origin, _) = sides
        .iter()
        .copied()
        .find(|(_, spare)| *spare >= 0.0)
        .unwrap_or_else(|| {
            sides
                .iter()
                .copied()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap_or((room.min, 0.0))
        });
    pos2(
        origin.x.clamp(room.left(), x_max),
        origin.y.clamp(room.top(), y_max),
    )
}

fn menu_row_keyboard_activated(ui: &Ui, response: &Response) -> bool {
    response.has_focus()
        && ui.input_mut(|input| {
            input.consume_key(Modifiers::NONE, Key::Enter)
                || input.consume_key(Modifiers::NONE, Key::Space)
        })
}

fn menu_header(ui: &mut Ui, title: &str, summary: &str) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), HEADER_HEIGHT), Sense::hover());
    response.widget_info(|| {
        WidgetInfo::labeled(WidgetType::Label, true, format!("{title}: {summary}"))
    });
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, t.color.bg_panel);
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border_strong),
    );
    painter.text(
        pos2(rect.left() + HEADER_INSET, rect.top() + 8.0),
        Align2::LEFT_TOP,
        title,
        theme::sans(tokens::FS_0, FontWeight::SemiBold),
        t.color.text,
    );
    let summary_font = theme::mono(tokens::FS_0, FontWeight::Medium);
    let summary = fit_text(
        painter,
        summary,
        &summary_font,
        (rect.width() - 2.0 * HEADER_INSET).max(1.0),
        t.color.text_faint,
    );
    painter.text(
        pos2(rect.left() + HEADER_INSET, rect.top() + 25.0),
        Align2::LEFT_TOP,
        summary,
        summary_font,
        t.color.text_faint,
    );
}

/// The width a menu a long press opens needs to show `page` whole: its
/// widest row or header, laid out as [`paint_row`] and [`menu_header`]
/// paint them, and its border.
fn touch_menu_width<B: MenuBinding, A: MenuAction>(
    ctx: &Context,
    view: &ContextMenuView<B, A>,
    page: Option<usize>,
) -> f32 {
    let width = |text: &str, font: egui::FontId| {
        ctx.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), font, Color32::WHITE)
                .size()
                .x
        })
    };
    let label_font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let end_font = theme::mono(tokens::FS_0, FontWeight::Regular);
    // A row: its icon, its label and, `end` wide, what stands at its end.
    let row = |label: &str, end: f32| {
        let end = if end > 0.0 { ICON_LABEL_GAP + end } else { 0.0 };
        2.0 * ROW_HORIZONTAL_PADDING
            + ICON_SIDE
            + ICON_LABEL_GAP
            + width(label, label_font.clone())
            + end
    };
    let header = view.summary.as_deref().map_or(0.0, |summary| {
        2.0 * HEADER_INSET
            + width(
                view.binding.title(),
                theme::sans(tokens::FS_0, FontWeight::SemiBold),
            )
            .max(width(
                summary,
                theme::mono(tokens::FS_0, FontWeight::Medium),
            ))
    });
    let (heading, entries) = match page.and_then(|page| view.pages.get(page)) {
        Some((_, entries)) => (vec![row("Back", 0.0)], entries),
        None => (
            view.choices
                .iter()
                .take(MAX_ROWS)
                .map(|choice| {
                    row(
                        &choice.identity,
                        width(kind_label(choice.target), end_font.clone()),
                    )
                })
                .collect(),
            &view.entries,
        ),
    };
    let commands = entries.iter().filter_map(|entry| match entry {
        ContextEntry::Command(command) => {
            let shortcut = if command.shortcut.is_empty() {
                0.0
            } else {
                width(&command.shortcut, end_font.clone())
            };
            let chevron = if command.action.turns_page() {
                ICON_SIDE * 0.8
            } else {
                0.0
            };
            Some(row(command.label, shortcut.max(chevron)))
        }
        ContextEntry::Separator => None,
    });
    // A point to spare, so the widest row's words are not clipped.
    heading
        .into_iter()
        .chain(commands)
        .fold(header, f32::max)
        .ceil()
        + 1.0
        + SURFACE_BORDER_WIDTH
}

/// What one command row shows.
struct MenuItem<'a> {
    icon: Option<ContextIcon>,
    label: &'a str,
    shortcut: &'a str,
    checked: Option<bool>,
}

fn menu_item(
    ui: &mut Ui,
    item: MenuItem<'_>,
    enabled: bool,
    disabled_reason: &'static str,
) -> Response {
    let MenuItem {
        icon,
        label,
        shortcut,
        checked,
    } = item;
    // A greyed row takes the keyboard's focus and no press, so the arrows
    // walk every row a reader can see, as the menu bar's do, and the row
    // says why it is grey.
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), ROW_HEIGHT),
        if enabled {
            Sense::click()
        } else {
            Sense::focusable_noninteractive()
        },
    );
    response.widget_info(|| match checked {
        Some(on) => WidgetInfo::selected(WidgetType::Checkbox, enabled, on, label),
        None => WidgetInfo::labeled(WidgetType::Button, enabled, label),
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        match checked {
            Some(on) => {
                node.set_role(egui::accesskit::Role::MenuItemCheckBox);
                node.set_toggled(on.into());
            }
            None => node.set_role(egui::accesskit::Role::MenuItem),
        }
        node.set_label(label);
        if !enabled {
            node.set_disabled();
            node.set_description(disabled_reason);
        }
        if enabled && !shortcut.is_empty() {
            node.set_keyboard_shortcut(shortcut);
        }
    });
    // A row that turns a setting on and off leads with its check, as the
    // menu bar's do, and with nothing while the setting is off.
    let lead = checked.map_or(icon, |on| on.then_some(ContextIcon::Check));
    paint_row(ui, rect, &response, enabled, lead, label, shortcut);

    response.menu_row_reason(disabled_reason)
}

/// One object under a long press: its name, its kind at the right end,
/// and a check when it is the selection.
fn choice_item(ui: &mut Ui, choice: &ChooserRow, selected: bool) -> Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    let kind = kind_label(choice.target);
    let name = format!("{kind} {}", choice.identity).trim_end().to_owned();
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, selected, &name));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::MenuItemRadio);
        node.set_label(name.as_str());
    });
    paint_row(
        ui,
        rect,
        &response,
        true,
        selected.then_some(ContextIcon::Check),
        &choice.identity,
        kind,
    );
    response
}

/// The chevron at the end of a row that turns the menu to another page.
fn paint_page_chevron(ui: &Ui, row: Rect, enabled: bool) {
    let t = Tokens::get(ui.ctx());
    let color = if enabled {
        t.color.text_faint
    } else {
        t.color.text_faint.gamma_multiply(0.4)
    };
    let side = ICON_SIDE * 0.8;
    let rect = Rect::from_min_size(
        pos2(
            row.right() - ROW_HORIZONTAL_PADDING - side,
            row.center().y - side * 0.5,
        ),
        vec2(side, side),
    );
    WorkbenchIcon::ChevronRight.paint(ui.painter(), rect, color);
}

/// A row's face: the press and hover fill, the icon, the label, and the
/// faint text at the right end (a shortcut, or a chosen object's kind).
fn paint_row(
    ui: &Ui,
    rect: Rect,
    response: &Response,
    enabled: bool,
    icon: Option<ContextIcon>,
    label: &str,
    shortcut: &str,
) {
    let t = Tokens::get(ui.ctx());
    let focused = enabled && response.has_focus();
    let hovered = enabled && response.hovered();
    if response.is_pointer_button_down_on() && enabled {
        ui.painter().rect_filled(rect, 3.0, t.color.bg_active);
    } else if hovered || focused {
        ui.painter().rect_filled(rect, 3.0, t.color.bg_hover);
    }

    let row_color = if hovered || focused {
        t.color.text
    } else {
        t.color.text_dim
    };
    let row_color = if enabled {
        row_color
    } else {
        row_color.gamma_multiply(0.4)
    };
    let faint = if enabled {
        t.color.text_faint
    } else {
        t.color.text_faint.gamma_multiply(0.4)
    };
    let icon_rect = Rect::from_min_size(
        pos2(
            rect.left() + ROW_HORIZONTAL_PADDING,
            rect.center().y - ICON_SIDE * 0.5,
        ),
        vec2(ICON_SIDE, ICON_SIDE),
    );
    if let Some(icon) = icon {
        icon.paint(ui.painter(), icon_rect, row_color);
    }

    let shortcut_font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let shortcut_width = if shortcut.is_empty() {
        0.0
    } else {
        ui.painter()
            .layout_no_wrap(shortcut.to_owned(), shortcut_font.clone(), faint)
            .size()
            .x
    };
    if !shortcut.is_empty() {
        ui.painter().text(
            pos2(rect.right() - ROW_HORIZONTAL_PADDING, rect.center().y),
            Align2::RIGHT_CENTER,
            shortcut,
            shortcut_font,
            faint,
        );
    }

    let label_left = icon_rect.right() + ICON_LABEL_GAP;
    let label_right = if !shortcut.is_empty() {
        rect.right() - ROW_HORIZONTAL_PADDING - shortcut_width - ICON_LABEL_GAP
    } else {
        rect.right() - ROW_HORIZONTAL_PADDING
    };
    let label_clip = Rect::from_min_max(
        pos2(label_left, rect.top()),
        pos2(label_right.max(label_left), rect.bottom()),
    );
    ui.painter().with_clip_rect(label_clip).text(
        pos2(label_left, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        row_color,
    );

    theme::paint_focus_ring(ui, response, rect);
}

/// The menu opens on its first row that can be chosen; the arrows then walk
/// every row, greyed ones included, as the menu bar's do.
fn manage_menu_focus(ui: &mut Ui, rows: &[ContextRow], focus_first: bool) {
    let Some(first) = rows.iter().find(|row| row.enabled).or_else(|| rows.first()) else {
        return;
    };
    if focus_first {
        first.response.request_focus();
        return;
    }

    let current = rows.iter().position(|row| row.response.has_focus());
    let movement = ui.input_mut(|input| {
        let modifiers = input.modifiers;
        if input.consume_key(modifiers, Key::ArrowDown) {
            Some(FocusMove::Next)
        } else if input.consume_key(modifiers, Key::ArrowUp) {
            Some(FocusMove::Previous)
        } else if input.consume_key(modifiers, Key::Home) {
            Some(FocusMove::First)
        } else if input.consume_key(modifiers, Key::End) {
            Some(FocusMove::Last)
        } else {
            None
        }
    });
    let Some(movement) = movement else {
        return;
    };
    let next = match movement {
        FocusMove::Next => current.map_or(0, |index| (index + 1) % rows.len()),
        FocusMove::Previous => current.map_or(rows.len() - 1, |index| {
            (index + rows.len() - 1) % rows.len()
        }),
        FocusMove::First => 0,
        FocusMove::Last => rows.len() - 1,
    };
    rows[next].response.request_focus();
    rows[next].response.scroll_to_me(None);
}

fn paint_copy_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let scale = rect.width().min(rect.height()) / 24.0;
    let origin = rect.center() - vec2(12.0, 12.0) * scale;
    let map = |x: f32, y: f32| origin + vec2(x, y) * scale;
    let stroke = Stroke::new((1.7 * rect.width() / 16.0).max(1.0), color);
    painter.rect_stroke(
        Rect::from_min_max(map(8.0, 4.0), map(20.0, 16.0)),
        1.0,
        stroke,
        StrokeKind::Middle,
    );
    painter.rect_stroke(
        Rect::from_min_max(map(4.0, 8.0), map(16.0, 20.0)),
        1.0,
        stroke,
        StrokeKind::Middle,
    );
}

fn fit_text(
    painter: &egui::Painter,
    text: &str,
    font: &egui::FontId,
    max_width: f32,
    color: Color32,
) -> String {
    if painter
        .layout_no_wrap(text.to_owned(), font.clone(), color)
        .size()
        .x
        <= max_width
    {
        return text.to_owned();
    }
    let mut output: String = text.chars().collect();
    while !output.is_empty() {
        output.pop();
        let candidate = format!("{}…", output.trim_end());
        if painter
            .layout_no_wrap(candidate.clone(), font.clone(), color)
            .size()
            .x
            <= max_width
        {
            return candidate;
        }
    }
    "…".to_owned()
}

fn context_shadow(active_tokens: &Tokens) -> Shadow {
    let color = if active_tokens.mode == tokens::Mode::Light {
        // rgb(41 46 50 / 22%), premultiplied to egui's Color32 storage.
        Color32::from_rgba_premultiplied(9, 10, 11, 56)
    } else {
        Color32::from_rgba_premultiplied(0, 0, 0, 97)
    };
    Shadow {
        offset: [0, 16],
        blur: 40,
        spread: 0,
        color,
    }
}

#[derive(Debug, Clone, Copy)]
enum FocusMove {
    Next,
    Previous,
    First,
    Last,
}

impl ContextIcon {
    fn paint(self, painter: &egui::Painter, rect: Rect, color: Color32) {
        match self {
            Self::Sliders => WorkbenchIcon::Sliders.paint(painter, rect, color),
            Self::Rotate => WorkbenchIcon::Rotate.paint(painter, rect, color),
            Self::Mirror => WorkbenchIcon::Mirror.paint(painter, rect, color),
            Self::MirrorVertical => WorkbenchIcon::MirrorVertical.paint(painter, rect, color),
            Self::Copy => paint_copy_icon(painter, rect, color),
            Self::Duplicate => WorkbenchIcon::Copy.paint(painter, rect, color),
            Self::Trash => WorkbenchIcon::Trash.paint(painter, rect, color),
            Self::Descend => WorkbenchIcon::Layers.paint(painter, rect, color),
            Self::Fit => WorkbenchIcon::ZoomFit.paint(painter, rect, color),
            Self::Probe => WorkbenchIcon::Probe.paint(painter, rect, color),
            Self::Check => WorkbenchIcon::Check.paint(painter, rect, color),
            Self::Back => WorkbenchIcon::ArrowLeft.paint(painter, rect, color),
            Self::Grid => WorkbenchIcon::Grid.paint(painter, rect, color),
            Self::Instance => WorkbenchIcon::Instance.paint(painter, rect, color),
            Self::Wire => WorkbenchIcon::Wire.paint(painter, rect, color),
            Self::Label => WorkbenchIcon::Label.paint(painter, rect, color),
            Self::Text => WorkbenchIcon::Text.paint(painter, rect, color),
            Self::SymbolPin => WorkbenchIcon::SymbolPin.paint(painter, rect, color),
            Self::Line => WorkbenchIcon::Line.paint(painter, rect, color),
            Self::Rectangle => WorkbenchIcon::Rectangle.paint(painter, rect, color),
            Self::Circle => WorkbenchIcon::Circle.paint(painter, rect, color),
            Self::Arc => WorkbenchIcon::Arc.paint(painter, rect, color),
            Self::Polygon => WorkbenchIcon::Polygon.paint(painter, rect, color),
            Self::Close => WorkbenchIcon::Close.paint(painter, rect, color),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SurfaceGeometry {
    width: f32,
    max_height: f32,
    radius: u8,
    header: f32,
    /// How many rows and rules the menu being placed is made of.
    commands: u32,
    separators: u32,
}

impl SurfaceGeometry {
    fn resolve<T>(
        ctx: &Context,
        invocation: ContextInvocation,
        entries: &[ContextEntry<T>],
    ) -> Self {
        Self::for_viewport(ctx.content_rect().size(), invocation, entries)
    }

    fn for_viewport<T>(
        viewport: egui::Vec2,
        invocation: ContextInvocation,
        entries: &[ContextEntry<T>],
    ) -> Self {
        let (commands, separators) = entries.iter().fold(
            (0_u32, 0_u32),
            |(commands, separators), entry| match entry {
                ContextEntry::Command(_) => (commands + 1, separators),
                ContextEntry::Separator => (commands, separators + 1),
            },
        );
        if invocation == ContextInvocation::Touch {
            Self {
                width: (viewport.x - 2.0 * TOUCH_VIEWPORT_INSET).clamp(1.0, TOUCH_MAX_WIDTH),
                max_height: (viewport.y * TOUCH_VIEWPORT_FRACTION).min(TOUCH_MAX_HEIGHT),
                radius: TOUCH_RADIUS,
                header: HEADER_HEIGHT,
                commands,
                separators,
            }
        } else {
            Self {
                width: DESKTOP_WIDTH,
                max_height: (viewport.y - 2.0 * DESKTOP_VIEWPORT_INSET).max(1.0),
                radius: DESKTOP_RADIUS,
                header: HEADER_HEIGHT,
                commands,
                separators,
            }
        }
    }

    fn outer_height(self) -> f32 {
        (self.header
            + self.commands as f32 * ROW_HEIGHT
            + self.separators as f32 * SEPARATOR_HEIGHT
            + SURFACE_BORDER_WIDTH)
            .min(self.max_height)
    }
}

#[cfg(test)]
mod tests;
