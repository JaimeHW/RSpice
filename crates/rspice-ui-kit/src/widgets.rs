//! The widget vocabulary of the design system.
//!
//! Each submodule implements one widget family, styled exclusively from the
//! active [`crate::tokens::Tokens`]. Widgets take data in and report
//! interactions out via [`egui::Response`] (or small result enums) — they
//! never reach into application state.

/// Report a widget's own disabled state on the response it returns.
///
/// A widget that draws its own disabled look — rather than deferring to
/// [`egui::Ui::add_enabled_ui`] — has to say so here too. `Ui::allocate_*` and
/// `Ui::interact` copy `enabled` from the **`Ui`**, which is still enabled, and
/// every disabled tooltip in egui keys off the response's own flag. Without
/// this the reason a call site attaches to a blocked control is dropped with
/// no diagnostic: the code reads as if it explains itself and nothing renders.
/// Hover for a disabled response is resolved from the rect rather than the
/// flag, so clearing it costs no hit testing.
pub fn mark_response_disabled(response: &mut egui::Response) {
    response.flags.remove(egui::response::Flags::ENABLED);
}

/// Whether the reader pressed `response`'s control while it was disabled.
///
/// egui gives a disabled control no click, so a press on one, a tap
/// included, is read from where the primary button was released. The caller
/// answers it by saying why the control is unavailable, so a reason never
/// lives only under a pointer that hovers.
#[must_use]
pub fn pressed_while_disabled(ui: &egui::Ui, response: &egui::Response) -> bool {
    !response.enabled()
        && response.contains_pointer()
        && ui.input(|input| input.pointer.primary_clicked())
}

fn refused_press_id() -> egui::Id {
    egui::Id::new("kit.refused_press")
}

/// Hand `reason`, why a greyed control the reader just pressed cannot act,
/// to the shell, which takes it with [`take_refused_press`] and raises it as
/// a notice.
pub fn refuse_press(ctx: &egui::Context, reason: impl Into<String>) {
    let reason = reason.into();
    ctx.data_mut(|data| data.insert_temp(refused_press_id(), reason));
    ctx.request_repaint();
}

/// Why the greyed control pressed since the last call cannot act, if one
/// was.
#[must_use]
pub fn take_refused_press(ctx: &egui::Context) -> Option<String> {
    ctx.data_mut(|data| data.remove_temp::<String>(refused_press_id()))
}

mod advisory_band;
mod anchored_panel;
mod button;
mod canvas_entry;
mod check_box;
mod chip;
mod combo;
mod command_form;
mod dialog;
mod docbar;
mod dock_strip;
mod entry_field;
mod filter_clear;
mod form;
mod list_row;
mod measurement_table;
mod menu;
mod menu_button;
mod menu_field;
mod menu_row;
pub mod notice;
mod ordered_chips;
mod ordered_list;
mod overflow_button;
mod page_bar;
#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
pub mod painted_runs;
mod pane;
mod pointer_note;
mod searchable_select;
mod segmented;
mod select;
mod setting_grid;
mod size_field;
mod status_mark;
mod switch;
pub mod table;
mod toast;
mod toggle_group;
mod tree;
mod type_ahead;
mod value_list;
mod view_switch;

pub use advisory_band::{
    HeldRunAnswer, HeldRunBand, advisory_band, held_run_band, refused_run_band,
};
pub use anchored_panel::AnchoredPanel;
pub use button::{Button, IconButton, compact_height, control_height};
pub use canvas_entry::{CanvasEntry, CanvasEntryChoice, CanvasEntryRows, canvas_entry_closed};
pub use check_box::{
    CHECK_BOX_SIDE, CheckState, paint_accent_radio_mark, paint_check_box, paint_radio_mark,
};
pub use chip::{chip, chip_width, compact_chip};
pub use combo::{Combo, fit_list, noted};
pub(crate) use command_form::middle_elided;
pub use command_form::{CommandForm, FieldLine, FormRows, ListEdit, ListWords, TableColumn};
pub use dialog::{
    DIALOG_BODY_INSET, DIALOG_SEARCH_WIDTH, Dialog, DialogChoice, DialogHintTone,
    DialogInitialFocus, DialogResponse, DialogSize, DialogTransactionTone, band_header,
    dialog_band, focus_is_within_modal,
};
pub use docbar::docbar_at_height;
pub use dock_strip::{DockAction, DockStrip, DockStripResponse, StripTab, TAB_STRIP_H};
pub use entry_field::{EntryField, EntryOutput, bar_field_refusal};
pub use filter_clear::{FILTER_CLEAR_INSET, filter_field_clear, search_field};
pub use form::name_control;
pub use form::{
    EmptyStandIn, choice_row, compact_field_refusal, compact_mono_input_with_unit, field_label,
    grid_field_refusal, input_row, kv_row, mono_input, mono_input_standing_in,
    mono_input_with_hint, mono_input_with_unit, switch_row, text_field, value_row,
};
pub use list_row::{ListLead, ListRename, ListRow, ListRowResponse, list_row_height};
pub use measurement_table::measurement_table;
pub use menu::{
    MenuPopup, MenuRowReason, context_menu_popup, menu_popup, menu_popup_at, menu_scroll_area,
    menu_separator, menu_style, menu_was_open, raise_context_menu, row_menu_popup,
    say_menu_row_reason,
};
pub use menu_button::menu_button;
pub use menu_field::{MENU_FIELD_GAP, menu_field};
pub use menu_row::{MenuMark, MenuRow, figure_end, menu_radio_rows};
pub use ordered_chips::{
    OrderedChipsEdit, ordered_chips, ordered_chips_width, required_ordered_chips,
    search_order_chips, search_order_chips_width,
};
pub use ordered_list::{
    OrderedList, OrderedListAction, OrderedListEdit, OrderedListLead, OrderedListTick,
};
pub use overflow_button::{overflow_button, overflow_button_width};
pub use page_bar::{
    ActionPlace, PAGE_BAR_GAP, PageBar, PageBarFilter, bar_actions, bar_actions_least, bar_button,
    bar_menu, compact_page_bar_height, focus_page_bar_filter, page_bar_height, page_bar_kind,
};
pub use pane::{
    PANE_FOOTER_H, PANE_HEADER_H, PANE_INSET, PANE_RAIL_W, PaneSide, dialog_pane_header,
    dialog_pane_header_height, pane_footer, pane_footer_inset, pane_header, pane_header_height,
    two_pane,
};
pub use pointer_note::{PointerNoteTone, PointerRefusal, paint_pointer_note, pointer_note_font};
pub use searchable_select::{SelectGroup, searchable_select};
pub use segmented::{
    SegmentedWidth, segmented, segmented_fitted_width, segmented_natural_width, segmented_where,
};
pub use select::{ConditionPanel, condition_panel};
pub use select::{
    EditableSelectOutput, SelectSwitch, compact_select_mono_width,
    compact_select_mono_with_details, compact_select_mono_with_response,
    compact_select_mono_with_response_muted, compact_select_with_response, editable_select_mono,
    editable_select_mono_width, flat_select_with_response, select_mono_with_response,
    select_named_with_details, select_value_width, select_width, select_with_details,
    select_with_disabled, select_with_response, select_with_response_muted, select_with_switch,
};
pub use select::{
    SelectOutput, narrow_select, paint_select_chevron, select, select_panel, squeezing_row,
};
pub use setting_grid::{SETTING_CONTROL_WIDTH, SETTING_GRID_GAP, SettingGrid, setting_value};
pub use size_field::{SizeEdit, SizeField, SizeFieldOutput, SizeUnit, parse_size, size_number};
pub use status_mark::{
    Outcome, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_GAP, PROBLEM_MARK_SIDE, Problem, StatusMark,
    busy_mark, paint_busy_mark, paint_busy_mark_in, paint_outcome_mark, paint_problem_mark,
    paint_status_mark, problem_line,
};
pub use switch::{SWITCH_WIDTH, paint_switch};
#[cfg(any(test, feature = "test-support"))]
pub use toast::Toast;
pub use toast::{NotificationAction, ToastKind, Toasts};
pub use toggle_group::{GroupToggle, toggle_group, toggle_group_width};
pub use tree::{TreeRow, TreeRowResult};
pub(crate) use value_list::REMOVE_SIDE;
pub use value_list::{ValueList, ValueListResponse, value_rows};
pub use view_switch::{ViewOption, view_switch};
