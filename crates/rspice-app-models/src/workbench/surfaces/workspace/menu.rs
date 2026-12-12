//! The right-click menus of the Models workspace: a part's, in the parts
//! table, and a model file's, in the navigator. Their rows are the feature's
//! commands, greyed with the reason while one cannot run, as the Tools menu
//! holds them. A right-click puts the part or the file in hand first, so the
//! menu acts on what it was opened over.

use egui::os::OperatingSystem;
use egui::{Key, Modifiers, Pos2, Rect, Response, Sense, Ui, Vec2};

use crate::state::command_catalog::{CommandKey, CommandPlatform};
use crate::ui::widgets::raise_context_menu;
use crate::workbench::chrome::title_bar::menu_entries::{
    MenuContext, MenuEntry, MenuLookup, menu_rows,
};
use crate::workbench::chrome::title_bar::{context_menu_over, context_menu_under_row};
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::framework::command_registry::CommandAvailability;
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;
use crate::workbench::models::commands::ModelsCommand;

const fn row(command: ModelsCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// A command under the label its menu gives it: the menu is the part's or
/// the file's, so its rows need not say which thing they act on.
const fn row_as(command: ModelsCommand, label: &'static str) -> MenuEntry {
    MenuEntry::command_as(command.key(), label)
}

/// What a part's row offers: the part first, then finding another and
/// bringing more in.
pub const PART_MENU: &[MenuEntry] = &[
    row(ModelsCommand::PlacePart),
    row_as(ModelsCommand::ReplaceModel, "Replace with\u{2026}"),
    row_as(ModelsCommand::UpdatePart, "Update\u{2026}"),
    MenuEntry::Separator,
    row(ModelsCommand::ModelEditor),
    row(ModelsCommand::ModelCreateProjectCopy),
    row(ModelsCommand::ModelSaveRevision),
    MenuEntry::Separator,
    row(ModelsCommand::FindPart),
    row(ModelsCommand::ModelNew),
    row(ModelsCommand::AddModelFile),
    row(ModelsCommand::AddModelFolder),
];

/// What a model file's row offers: the file first, then bringing more in.
pub const FILE_MENU: &[MenuEntry] = &[
    row_as(ModelsCommand::LocateModelFile, "Locate\u{2026}"),
    row_as(ModelsCommand::ReloadModelFile, "Reload"),
    row_as(ModelsCommand::CopyModelFileIntoProject, "Copy into project"),
    row_as(ModelsCommand::RemoveModelFile, "Remove\u{2026}"),
    MenuEntry::Separator,
    row(ModelsCommand::ModelNew),
    row(ModelsCommand::AddModelFile),
    row(ModelsCommand::AddModelFolder),
];

/// What a menu's rows read, answered from the feature's context lent with
/// its menus' answers.
struct Lookup<'c, 'a>(&'c Cx<'a, ModelsFeature>);

impl MenuLookup for Lookup<'_, '_> {
    fn menu_label(&self, key: CommandKey) -> std::borrow::Cow<'static, str> {
        self.0.commands.label(key).into()
    }

    fn shortcut_label(
        &self,
        key: CommandKey,
        platform: CommandPlatform,
        os: OperatingSystem,
    ) -> String {
        self.0
            .model
            .preferences
            .shortcuts()
            .resolved_label(self.0.commands, key, platform, os)
    }

    fn availability(&self, key: CommandKey) -> CommandAvailability {
        self.0.foreign_availability(key)
    }

    /// None of the menus' commands switches a state on and off.
    fn checked(&self, _key: CommandKey) -> Option<bool> {
        None
    }

    /// None of the menus' commands has a toolbar button whose icon its row
    /// would wear.
    fn command_icon(&self, _key: CommandKey) -> Option<WorkbenchIcon> {
        None
    }

    fn holds(&self, context: MenuContext, platform: CommandPlatform, os: OperatingSystem) -> bool {
        context.holds(&*self.0.wb, &*self.0.model, &*self.0.platform, platform, os)
    }

    fn recent_files(&self) -> &[rspice_app_services::services::recent_files::RecentFile] {
        &self.0.platform.recent_files
    }
}

/// The menu of the part in hand, opened at `asked` when its row asked for it
/// this frame.
pub(super) fn part_menu(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, asked: Option<Pos2>) {
    let ctx = ui.ctx().clone();
    let anchor = ui.interact(
        Rect::from_min_size(ui.min_rect().min, Vec2::ZERO),
        egui::Id::new("workbench.models.part-menu"),
        Sense::hover(),
    );
    let before = anchor.id.with("keyboard before");
    if let Some(position) = asked {
        let table = ctx.memory(|memory| memory.focused());
        ctx.data_mut(|data| data.insert_temp(before, table));
        raise_context_menu(&anchor, position);
    }
    let chosen = context_menu_over(&anchor, "Part menu", |ctx| {
        menu_rows(PART_MENU, &Lookup(cx), ctx)
    });
    // Escape gives the keyboard back to what the menu opened over, which
    // here is the table.
    if anchor.has_focus()
        && let Some(table) = ctx.data(|data| data.get_temp::<Option<egui::Id>>(before).flatten())
    {
        ctx.memory_mut(|memory| memory.request_focus(table));
    }
    if let Some(choice) = chosen {
        cx.execute(choice.command());
    }
}

/// Whether the reader asks for the menu of the row `response` draws: a
/// right-click or a long touch, or Shift+F10 or the Menu key on the row that
/// has the keyboard.
pub(super) fn asks_for_file_menu(response: &Response) -> bool {
    if response.secondary_clicked() {
        return true;
    }
    let keyed = response.has_focus()
        && (response
            .ctx
            .input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::F10))
            || rspice_ui_kit::input::menu_key_pressed(&response.ctx));
    if keyed {
        raise_context_menu(response, response.rect.left_bottom());
    }
    keyed
}

/// The menu of the model file the navigator shows, under `row`, the file's
/// row there.
pub(super) fn file_menu(cx: &mut Cx<'_, ModelsFeature>, row: &Response) {
    let chosen = context_menu_under_row(row, "Model file menu", |ctx| {
        menu_rows(FILE_MENU, &Lookup(cx), ctx)
    });
    if let Some(choice) = chosen {
        cx.execute(choice.command());
    }
}

/// Whether one of the workspace's right-click menus is open, or may open on
/// what this frame carries: a secondary click, a touch held past a click,
/// Shift+F10 or the Menu key. The shell takes the dispatcher's answers the
/// menus' rows read only then.
#[must_use]
pub fn menu_may_show(ctx: &egui::Context) -> bool {
    if egui::Popup::is_any_open(ctx) {
        return true;
    }
    let max_click = ctx.options(|options| options.input_options.max_click_duration);
    let held_or_clicked = ctx.input(|input| {
        let held = input.any_touches()
            && input.pointer.primary_down()
            && input
                .pointer
                .press_start_time()
                .is_some_and(|start| input.time - start > max_click);
        input.pointer.secondary_clicked() || held || input.key_pressed(Key::F10)
    });
    held_or_clicked || rspice_ui_kit::input::menu_key_pressed(ctx)
}
