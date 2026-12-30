//! The shell's host: which owner draws at each contribution point, and what
//! the containers draw around the points that depend on an owner's state.
//!
//! The containers name no owner; this table does. Each point resolves to its
//! owner's function in the order the arms are listed and on the conditions
//! they test, the first arm that matches winning, so an arm listed earlier
//! takes a point from one listed later. The owner draws in the `Ui` the
//! container handed over.
//!
//! The containers hold the commands they offer by key. Here, and only here,
//! a key becomes the command it names, which then answers as it always has.

mod menus;
mod palette_icons;
pub(crate) mod project;
mod status_order;
#[cfg(test)]
pub(crate) use status_order::last_run_words;
pub(in crate::workbench) use status_order::unmet_tests_title;

use egui::Ui;
use egui::os::OperatingSystem;

use crate::workbench::commands::vocabulary::{CommandRegistry, ShellCommand, command_registry};
use crate::workbench::features;
use crate::workbench::{AppState, RSpiceApp};
use menus::{APPLICATION_MENU, COMPACT_MENU, application_menu_entries};
use rspice_app_cloud::workbench::cloud::CloudFeature;
use rspice_app_code::workbench::code::{SOURCE_EDITOR_MENU, SourceFeature};
use rspice_app_models::workbench::models::ModelsFeature;
use rspice_app_models::workbench::surfaces::workspace::menu_may_show as models_menu_may_show;
use rspice_app_project::workbench::project::ProjectFeature;
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_results::workbench::results::ResultsFeature;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    ProjectCloseDestination, RevertReviewToken,
};
use rspice_app_services::workbench::slots::platform::PlatformState;
use rspice_app_sheets::workbench::sheets::SheetsFeature;
use rspice_app_simulate::workbench::simulate::SimulateFeature;
use rspice_app_state::diagnostics::LogAnchor;
use rspice_app_state::state::command_catalog::{CommandKey, CommandPlatform};
use rspice_app_state::state::{CellViewRef, VerificationPage, ViewType};
use rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_app_state::workbench::app_state::waivers::WaiverTarget;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::icons::Icon;
use rspice_app_workbench::ui::widgets::NotificationAction;
use rspice_app_workbench::workbench::app::dialogs::confirmation::ConfirmationHost;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationResponse;
use rspice_app_workbench::workbench::chrome::title_bar::application_menus::{
    self, ApplicationMenu,
};
use rspice_app_workbench::workbench::chrome::title_bar::menu_entries::{MenuEntry, menu_keys};
use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;
use rspice_app_workbench::workbench::framework::command_registry::WorkbenchCommand;
use rspice_app_workbench::workbench::framework::command_registry::{Registry, ids};
use rspice_app_workbench::workbench::framework::feature::{CloudSessionPort, ModelsPort};
use rspice_app_workbench::workbench::framework::host::{
    DocumentHost, Host, InspectorScope, NavigatorAction, NavigatorSection, Point, ProblemsHost,
    RailEntry, StatusCell, ToolbarScope, ToolbarSlot,
};
use rspice_app_workbench::workbench::framework::workbench_host::{ConsoleHost, WorkbenchHost};
use rspice_app_workbench::workbench::layout::LayoutSpec;
use rspice_app_workbench::workbench::localization::MessageId;
use rspice_app_workbench::workbench::state::DesignDockPage;
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocument;
use rspice_app_workbench::workbench::state::workbench_session::{
    WorkbenchSession, WorkspaceDocumentId,
};
use rspice_ui_kit::panels::WorkbenchIcon;

/// A route whose surface brings its own toolbar, in place of its
/// workspace's. No route does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceOwner {}

impl Host for RSpiceApp {
    type WorkspaceKey = Workspace;
    type SurfaceKey = SurfaceOwner;
    type Layout = LayoutSpec;
    type StatusFrame = status_order::StatusReadings;
    type Menu = ApplicationMenu;
    type MenuEntry = MenuEntry;

    fn contribute(&mut self, point: Point<Workspace, SurfaceOwner, LayoutSpec>, ui: &mut Ui) {
        let app = self;
        match point {
            // The stage: a route that opens a surface of its own takes it
            // from the workspace's page.
            Point::Surface(workspace) => {
                use rspice_app_code::workbench::surfaces::{netlist, veriloga};

                if workspace != Workspace::Stimulus {
                    settle_left_stimulus_field(app);
                }
                use rspice_app_design::workbench::surfaces::stimulus;
                use rspice_app_project::workbench::surfaces::project;
                use rspice_app_simulate::workbench::surfaces::{simulate, verify};

                match workspace {
                    // The shell calls the project feature's surface by name
                    // until the feature registers it: the chrome, then the
                    // page in front, in the one fill the open project's
                    // workspace paints, each with what it raised answered as
                    // it returns, so the page draws what the chrome asked for
                    // in the same frame.
                    Workspace::Project => {
                        let ctx = ui.ctx().clone();
                        project::poll_completions(&ctx, &mut features::cx(app));
                        if app.state.platform.project_lifecycle.is_open() {
                            let fill = rspice_app_workbench::ui::tokens::Tokens::get(&ctx)
                                .color
                                .bg_app;
                            egui::Frame::new().fill(fill).show(ui, |ui| {
                                // The application's central panel zeroes item
                                // spacing before handing a surface the frame; a
                                // page that inherits it instead of asserting it
                                // grows a four-pixel seam of background under
                                // every band the moment it is drawn anywhere
                                // else, which is where these pages get reviewed.
                                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                                project::chrome(
                                    &mut features::cx_with_foreign_answers(app, |_| true),
                                    ui,
                                );
                                app.after_contribution();
                                self::project::page(ui, app);
                                app.after_contribution();
                            });
                        } else {
                            self::project::show_landing(ui, app);
                        }
                    }
                    // While a deck owns the project and no schematic is
                    // drawn yet, its landing stands in for the document,
                    // drawn by the source feature in its context.
                    Workspace::Design if app.state.is_netlist_first_without_schematic() => {
                        features::show_surface::<SourceFeature>(app, ui);
                    }
                    // The design feature draws the document in its context.
                    // Code's Verilog-A tab draws a Verilog-A view's source
                    // under the feature's banners and tool options, in the
                    // source feature's context: the page puts its editor in
                    // front, then draws holding the source menu's answers
                    // while the menu is open or opening, and whether an
                    // application-modal dialog is open. What its interface
                    // strip asks of design is answered once the stage has
                    // drawn. The touch strip draws last, over the canvas the
                    // document drew, reading its commands' answers only where
                    // it draws.
                    Workspace::Design => {
                        use rspice_app_design::workbench::design::DesignFeature;

                        let verilog_a = app
                            .state
                            .model
                            .workspace
                            .content
                            .active_view_is_hdl_source();
                        features::show_surface::<DesignFeature>(app, ui);
                        if verilog_a {
                            let application_modal = app.state.application_modal_open();
                            veriloga::prepare(&mut features::cx(app));
                            let ctx = ui.ctx().clone();
                            veriloga::show(
                                ui,
                                &mut features::cx_with_menu_answers(app, |app| {
                                    veriloga::source_menu_open(&ctx, &app.state.workbench)
                                })
                                .with_application_modal(application_modal),
                            );
                        }
                        if let Some(canvas) = app.state.design.touch_strip_canvas.take()
                            && app.state.workbench.current_route().surface_id()
                                == rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId::Design
                        {
                            let ctx = ui.ctx().clone();
                            rspice_app_design::schematic::view::show_mobile_canvas_controls(
                                &ctx,
                                &mut features::surface_cx::<DesignFeature>(app, |_| {
                                    rspice_schematic_editor::view::pointer_target::canvas_touch_mode(
                                        &ctx,
                                    )
                                }),
                                canvas,
                            );
                        }
                    }
                    // A deck runs as written: its own setup cards stand in for
                    // the plan editor, drawn by the source feature.
                    Workspace::Simulate if app.state.runs_its_deck() => {
                        features::show_surface::<SourceFeature>(app, ui);
                    }
                    // The surface's carried-over transactions land before
                    // the shell takes the answers it reads.
                    Workspace::Simulate => {
                        simulate::prepare(&mut features::cx(app));
                        let page = app.state.simulate.simulation_page;
                        simulate::show(
                            ui,
                            &mut features::cx_with_foreign_answers(app, |_| {
                                simulate::reads_foreign_answers(page)
                            }),
                        );
                    }
                    Workspace::Stimulus => stimulus::show(ui, &mut features::cx(app)),
                    // A state's card offers Run again as Run plan answers.
                    Workspace::Results => {
                        features::show_surface_reading::<ResultsFeature>(app, ui, |_| true);
                    }
                    Workspace::Verify => verify::show(ui, &mut features::cx(app)),
                    Workspace::Models => {
                        let menu_open = models_menu_may_show(ui.ctx());
                        features::show_surface_with_menus::<ModelsFeature>(app, ui, menu_open);
                    }
                    Workspace::Netlist => {
                        netlist::prepare_workspace(&mut features::cx(app));
                        // The page's context holds its menu's answers only
                        // while the source editor's menu is open or opening.
                        let ctx = ui.ctx().clone();
                        netlist::show_prepared(
                            ui,
                            &mut features::cx_with_menu_answers(app, |app| {
                                netlist::source_menu_open(
                                    &ctx,
                                    &app.state.model,
                                    &app.state.code.netlist,
                                )
                            }),
                        );
                    }
                }
                // A hand-off a page raised on its way into another workspace
                // is answered once the page has drawn, as a feature's command
                // has its own answered once it returns.
                app.after_contribution();
            }
            // A workspace's navigator, below the heading and the filter field.
            Point::Navigator(workspace) => {
                use rspice_app_design::workbench::design::DesignFeature;
                use rspice_app_design::workbench::design::navigator as design;
                use rspice_app_design::workbench::design::navigator::stimulus;

                match workspace {
                    // What the reader asked of the code navigator is
                    // answered once it has drawn.
                    Workspace::Netlist => {
                        features::show_navigator::<SourceFeature>(app, ui);
                        app.after_contribution();
                    }
                    // A deck project's Design and Simulate pages, a Verilog-A
                    // module's: the source feature's navigator.
                    Workspace::Simulate if app.state.runs_its_deck() => {
                        features::show_navigator::<SourceFeature>(app, ui);
                        app.after_contribution();
                    }
                    Workspace::Design
                        if app.state.is_netlist_first_without_schematic()
                            || app
                                .state
                                .model
                                .workspace
                                .content
                                .active_view_is_hdl_source() =>
                    {
                        features::show_navigator::<SourceFeature>(app, ui);
                        app.after_contribution();
                    }
                    // The design feature draws a schematic's navigator or a
                    // symbol's, holding Show in netlist's answer while a
                    // row's menu may draw. A hand-off the navigator raised
                    // into another workspace is answered once it has drawn.
                    Workspace::Design => {
                        let ctx = ui.ctx().clone();
                        features::show_navigator_reading::<DesignFeature>(app, ui, |_| {
                            design::row_menu_may_show(&ctx)
                        });
                        app.after_contribution();
                    }
                    Workspace::Results => {
                        features::show_navigator_reading::<ResultsFeature>(app, ui, |_| true);
                        app.after_contribution();
                    }
                    // The Project workspace keeps no navigator: each page's
                    // list is its own picker.
                    Workspace::Project => {}
                    Workspace::Simulate => {
                        features::show_navigator::<SimulateFeature>(app, ui);
                        app.after_contribution();
                    }
                    Workspace::Stimulus => stimulus::show(ui, &mut features::cx(app)),
                    Workspace::Verify => features::show_navigator::<SimulateFeature>(app, ui),
                    Workspace::Models => {
                        let menu_open = models_menu_may_show(ui.ctx());
                        features::show_navigator_with_menus::<ModelsFeature>(app, ui, menu_open);
                        app.after_contribution();
                    }
                }
            }
            Point::Inspector(InspectorScope::AnyWorkspace) => {
                features::show_inspector_reading::<ResultsFeature>(app, ui, |_| true);
                app.after_contribution();
            }
            // A workspace's own inspector section.
            Point::Inspector(InspectorScope::Workspace(workspace)) => {
                use rspice_app_design::workbench::design::DesignFeature;
                use rspice_app_design::workbench::design::inspector as design;
                use rspice_app_design::workbench::design::inspector::stimulus;

                if workspace == Workspace::Design {
                    settle_left_dock_page(app);
                }
                match workspace {
                    // Design's Setup page: the active test's analyses,
                    // variables and outputs beside the drawing, drawn by the
                    // simulate feature, whose pages edit the same test. What
                    // it raised is answered once it has drawn.
                    Workspace::Design
                        if app.state.workbench.design_dock_page == DesignDockPage::Setup =>
                    {
                        rspice_app_simulate::workbench::docks::setup_panel::show(
                            &mut features::cx::<SimulateFeature>(app),
                            ui,
                        );
                        app.after_contribution();
                    }
                    // What the reader asked of the project inspector is
                    // answered once it has drawn. Whatever raised a request
                    // for straight after its call had it answered as that
                    // call returned, so this answers only the inspector's.
                    Workspace::Project => {
                        features::show_inspector::<ProjectFeature>(app, ui);
                        app.after_contribution();
                    }
                    // A Verilog-A module is inspected for what it compiles
                    // to, and a deck project's Design page for its deck: not
                    // for a schematic selection neither has.
                    Workspace::Design
                        if app.state.is_netlist_first_without_schematic()
                            || app
                                .state
                                .model
                                .workspace
                                .content
                                .active_view_is_hdl_source() =>
                    {
                        features::show_inspector::<SourceFeature>(app, ui);
                    }
                    // The design feature draws a schematic's inspector or a
                    // symbol's. The inline edit the selection moved off is
                    // settled first and what that raised answered, so the
                    // answers the inspector reads are for the selection it
                    // shows. What the inspector raised is answered once it
                    // has drawn; then, when it inspects nothing, the sheet's
                    // section draws in its place.
                    Workspace::Design => {
                        design::prepare(&mut features::cx(app));
                        app.after_contribution();
                        features::show_inspector_modal::<DesignFeature>(app, ui, |_| true);
                        app.after_contribution();
                        if std::mem::take(&mut app.state.design.inspector_yields_to_sheet) {
                            app.contribute(
                                Point::Inspector(InspectorScope::Document(Workspace::Design)),
                                ui,
                            );
                        }
                    }
                    // A deck project's Simulate page inspects its deck.
                    Workspace::Simulate if app.state.runs_its_deck() => {
                        features::show_inspector::<SourceFeature>(app, ui);
                    }
                    Workspace::Simulate => {
                        features::show_inspector::<SimulateFeature>(app, ui);
                        app.after_contribution();
                    }
                    // The stimulus inspector's verbs into another workspace are
                    // answered once it has drawn.
                    Workspace::Stimulus => {
                        stimulus::show(ui, &mut features::cx(app));
                        app.after_contribution();
                    }
                    Workspace::Results => {
                        features::show_inspector_reading::<ResultsFeature>(app, ui, |_| true);
                        app.after_contribution();
                    }
                    Workspace::Verify => features::show_inspector::<SimulateFeature>(app, ui),
                    // The Models workspace keeps no inspector: its page shows
                    // the part in hand beside the parts.
                    Workspace::Models => {}
                    Workspace::Netlist => features::show_inspector::<SourceFeature>(app, ui),
                }
            }
            // The section that inspects a workspace's document itself: the
            // drawing sheet, which the sheets feature draws.
            Point::Inspector(InspectorScope::Document(Workspace::Design)) => {
                features::show_inspector::<SheetsFeature>(app, ui);
                app.after_contribution();
            }
            Point::Inspector(InspectorScope::Document(_)) => {}
            // The toolbar's lane: the tools of whoever its scope names.
            Point::Toolbar(ToolbarSlot::Tools(scope), layout) => {
                use rspice_app_code::workbench::code::toolbar::{
                    DECK_SETUP_TOOLBAR, NETLIST_TOOLBAR, VERILOGA_TOOLBAR,
                };
                use rspice_app_design::workbench::design::DesignFeature;
                use rspice_app_design::workbench::design::toolbar::{
                    SCHEMATIC_TOOLBAR, STIMULUS_TOOLBAR, SYMBOL_TOOLBAR,
                };
                use rspice_app_models::workbench::chrome::toolbar::models::models_tools;
                use rspice_app_project::workbench::chrome::toolbar::project::{
                    no_project_tools, project_tools,
                };
                use rspice_app_results::workbench::chrome::toolbar::results::offered_tool_groups;
                use rspice_app_simulate::workbench::chrome::toolbar::simulate::verification_tools;
                use rspice_app_simulate::workbench::simulate::toolbar::SIMULATE_TOOLBAR;
                use rspice_app_workbench::workbench::chrome::toolbar::{
                    context_separator, toolbar_icon_command,
                };

                match scope {
                    ToolbarScope::NoProject => no_project_tools(ui, app, layout),
                    ToolbarScope::Surface(owner) => match owner {},
                    ToolbarScope::Workspace(workspace) => match workspace {
                        Workspace::Project => project_tools(ui, app, layout),
                        // No schematic to draw on, edit, zoom, check or view:
                        // the run controls every workspace has are the bar.
                        Workspace::Design if app.state.is_netlist_first_without_schematic() => {}
                        Workspace::Design
                            if app.state.model.workspace.content.active_view_type()
                                == Some(ViewType::Symbol) =>
                        {
                            features::show_toolbar::<DesignFeature>(
                                app,
                                ui,
                                SYMBOL_TOOLBAR,
                                layout,
                            );
                            app.after_contribution();
                        }
                        Workspace::Design
                            if app
                                .state
                                .model
                                .workspace
                                .content
                                .active_view_is_hdl_source() =>
                        {
                            features::show_toolbar::<SourceFeature>(
                                app,
                                ui,
                                VERILOGA_TOOLBAR,
                                layout,
                            );
                        }
                        Workspace::Design => {
                            features::show_toolbar::<DesignFeature>(
                                app,
                                ui,
                                SCHEMATIC_TOOLBAR,
                                layout,
                            );
                            app.after_contribution();
                        }
                        // A deck runs as written: no plan to validate, preflight
                        // or set options for, only the deck to open.
                        Workspace::Simulate if app.state.runs_its_deck() => {
                            features::show_toolbar::<SourceFeature>(
                                app,
                                ui,
                                DECK_SETUP_TOOLBAR,
                                layout,
                            );
                        }
                        // What a test is built and checked with; Run and
                        // the run chip stay the trailing group's.
                        Workspace::Simulate => {
                            features::show_toolbar::<SimulateFeature>(
                                app,
                                ui,
                                SIMULATE_TOOLBAR,
                                layout,
                            );
                            app.after_contribution();
                        }
                        Workspace::Stimulus => {
                            features::show_toolbar::<DesignFeature>(
                                app,
                                ui,
                                STIMULUS_TOOLBAR,
                                layout,
                            );
                            app.after_contribution();
                        }
                        Workspace::Results => {
                            for (index, group) in offered_tool_groups().enumerate() {
                                if index > 0 {
                                    context_separator(ui, layout);
                                }
                                for &(key, icon) in group {
                                    toolbar_icon_command(ui, app, key, icon, layout);
                                }
                            }
                        }
                        Workspace::Verify => verification_tools(ui, app, layout),
                        Workspace::Models => models_tools(ui, app, layout),
                        Workspace::Netlist => {
                            features::show_toolbar::<SourceFeature>(
                                app,
                                ui,
                                NETLIST_TOOLBAR,
                                layout,
                            );
                        }
                    },
                }
            }
            // The trailing group: the run controls, then the plan chip and the
            // PVT selector where the layout has room for them, drawn in the
            // simulate feature's context with the dispatcher's answers; what
            // it raised is answered once it has drawn.
            Point::Toolbar(ToolbarSlot::Trailing, layout) => {
                rspice_app_simulate::workbench::simulate::chrome::show_trailing(
                    &mut features::cx_with_foreign_answers(app, |_| true),
                    ui,
                    layout,
                );
                app.after_contribution();
            }
            // The live session's presence, which the cloud feature draws and
            // answers in its context.
            Point::Presence { large_targets } => {
                CloudFeature::show_presence(&mut features::cx(app), ui, large_targets);
                app.after_contribution();
            }
            // Only the main window follows somebody.
            Point::Followed => {
                if ui.ctx().viewport_id() == egui::ViewportId::ROOT {
                    CloudFeature::show_whom_it_follows(&mut features::cx(app), ui);
                }
            }
        }
    }

    fn navigator_section(&self, workspace: Workspace) -> NavigatorSection {
        let app = self;
        let messages = app.state.workbench.messages();
        let title: std::borrow::Cow<'static, str> = match workspace {
            Workspace::Project => "Project".into(),
            Workspace::Design => "Design navigator".into(),
            // The rail's first list heads it: the tests, over the open
            // one's pages.
            Workspace::Simulate => "Tests".into(),
            // The list of the project's stimuli; Simulate's page that
            // chooses among them for a test is its "Stimuli".
            Workspace::Stimulus => messages.text(MessageId::StimulusLibraryPaneTitle).into(),
            Workspace::Results => "Data browser".into(),
            // The views, then the plan's runs under their own header.
            Workspace::Verify => "Views".into(),
            Workspace::Models => "Models".into(),
            Workspace::Netlist => messages.text(MessageId::NetlistNavigatorTitle).into(),
        };
        let placeholder: std::borrow::Cow<'static, str> = match workspace {
            Workspace::Project => "".into(),
            Workspace::Design => "Find instance, net or port…".into(),
            Workspace::Simulate => "".into(),
            Workspace::Stimulus => messages.text(MessageId::StimulusLibrarySearchHint).into(),
            Workspace::Results => "Find signal, expression or run…".into(),
            // The filter narrows the open view's rows, so it names them.
            Workspace::Verify => match app.state.simulate.verification_page {
                VerificationPage::Specifications
                | VerificationPage::Corners
                | VerificationPage::MonteCarlo => "Filter specifications…".into(),
                VerificationPage::Checks | VerificationPage::Reference => "Filter checks…".into(),
            },
            // The page's bar holds the parts' filter.
            Workspace::Models => "".into(),
            Workspace::Netlist => messages.text(MessageId::NetlistNavigatorFilterHint).into(),
        };
        NavigatorSection {
            title,
            placeholder,
            // The design navigator draws its search inside its own band. The
            // data browser leads with its tab band and owns the search below
            // it, because the query and the kind/sort facets filter the tab
            // that is showing — a search above the tabs would read as
            // filtering all three at once.
            // Simulate's rail is its tests and a page list short enough to
            // read whole, so it keeps no filter.
            container_draws_search: !matches!(
                workspace,
                Workspace::Design | Workspace::Results | Workspace::Simulate | Workspace::Models
            ),
            pins_scroll_bar: match workspace {
                Workspace::Verify => Some(
                    rspice_app_simulate::workbench::docks::navigator::verify::verification_navigator_requires_scroll,
                ),
                _ => None,
            },
            // The tests are counted over their list, and a new one is made
            // where they are listed.
            count: (workspace == Workspace::Simulate)
                .then(|| app.state.model.sim_setup.plan_order().len().to_string()),
            action: (workspace == Workspace::Simulate).then_some(NavigatorAction {
                command: rspice_app_simulate::workbench::simulate::commands::SimulateCommand::NewTest
                    .key(),
                icon: WorkbenchIcon::Add,
                label: "New test",
            }),
        }
    }

    fn commit_inspector_section(&mut self, scope: InspectorScope<Workspace>, ctx: &egui::Context) {
        if scope == InspectorScope::Document(Workspace::Design) {
            features::commit_inspector::<SheetsFeature>(self, ctx);
        }
    }

    fn inspector_scope(&self, workspace: Workspace) -> InspectorScope<Workspace> {
        // A trace inspected under the drawing takes the Inspector page, not
        // the Setup page beside it.
        let setup_page = workspace == Workspace::Design
            && self.state.workbench.design_dock_page == DesignDockPage::Setup;
        if plotted_trace_is_inspected(self) && !setup_page {
            InspectorScope::AnyWorkspace
        } else {
            InspectorScope::Workspace(workspace)
        }
    }

    fn inspector_kind(&self, scope: InspectorScope<Workspace>) -> Option<String> {
        match scope {
            InspectorScope::Workspace(Workspace::Verify)
            | InspectorScope::Document(Workspace::Verify) => {
                rspice_app_simulate::workbench::surfaces::verify::monte_carlo_heading(
                    &self.state.model,
                    &self.state.simulate,
                )
                .map(|(_, kind)| kind.to_owned())
            }
            _ => None,
        }
    }

    fn inspector_title(&self, scope: InspectorScope<Workspace>) -> String {
        let app = self;
        let workspace = match scope {
            InspectorScope::AnyWorkspace => return "Result details".to_owned(),
            InspectorScope::Workspace(workspace) | InspectorScope::Document(workspace) => workspace,
        };
        let messages = app.state.workbench.messages();
        match workspace {
            // Nothing selected on the page, the inspector shows the project.
            Workspace::Project
                if rspice_app_project::workbench::docks::inspector::project::inspects_project(
                    app.state.project.project_page,
                    &app.state.model,
                    app.state.project.builtin_models.open,
                    &app.state.project.project_dependency_selection,
                ) =>
            {
                "Project".to_owned()
            }
            Workspace::Project => match app.state.project.project_page {
                ProjectPage::Overview => "Project".to_owned(),
                ProjectPage::Library => "Cell view".to_owned(),
                ProjectPage::Configuration => "Configuration".to_owned(),
                ProjectPage::Dependencies => "Dependency".to_owned(),
            },
            // A chosen Monte Carlo specification or trial names itself.
            Workspace::Verify => {
                rspice_app_simulate::workbench::surfaces::verify::monte_carlo_heading(
                    &app.state.model,
                    &app.state.simulate,
                )
                .map_or_else(
                    || app.state.simulate.verification_page.label().to_owned(),
                    |(title, _)| title,
                )
            }
            Workspace::Netlist => messages.text(MessageId::NetlistInspectorTitle),
            // A deck project's Design and Simulate pages inspect its deck.
            Workspace::Design | Workspace::Simulate if app.state.deck_stands_in(workspace) => {
                messages.text(MessageId::NetlistInspectorTitle)
            }
            // A result sheet's context panel is named by the sheet it is
            // reading, the way every other workspace names its subject, and
            // a sheet that reads several analyses by the one it is reading.
            Workspace::Results => {
                let analysis = app
                    .state
                    .model
                    .simulation
                    .active_analysis()
                    .map(|analysis| analysis.analysis_type);
                format!(
                    "{} details",
                    app.state
                        .results
                        .results
                        .session
                        .viewer
                        .subject_label(analysis)
                )
            }
            Workspace::Design => "Inspector".to_owned(),
            Workspace::Simulate => "Analysis".to_owned(),
            Workspace::Stimulus => messages.text(MessageId::StimulusDetailsPaneTitle),
            // No inspector, so no heading over one.
            Workspace::Models => String::new(),
        }
    }

    fn toolbar_scope(&self, workspace: Workspace) -> ToolbarScope<Workspace, SurfaceOwner> {
        let app = self;
        if !app.state.platform.project_lifecycle.is_open() {
            return ToolbarScope::NoProject;
        }
        ToolbarScope::Workspace(workspace)
    }

    fn title_cell(&self, workspace: Workspace) -> String {
        use rspice_app_code::workbench::chrome::title_bar::code::code_title_cell;
        use rspice_app_design::workbench::chrome::title_bar::design::design_title_cell;

        let app = self;
        match workspace {
            // The page tabs under the title name the page in front, so the
            // narrow layout's title names the project.
            Workspace::Project => app
                .state
                .model
                .workspace
                .content
                .project
                .display_name()
                .to_owned(),
            // A deck project has no cell view in Design or plan in Simulate
            // to name.
            Workspace::Design | Workspace::Simulate if app.state.deck_stands_in(workspace) => app
                .state
                .model
                .workspace
                .content
                .project
                .display_name()
                .to_owned(),
            Workspace::Design => design_title_cell(&app.state.model),
            // The test in front, as the run chip and the page bar name it.
            Workspace::Simulate => app
                .state
                .model
                .sim_setup
                .active_plan_name()
                .as_str()
                .to_owned(),
            // The stimulus open in the library, as Design names its cell
            // and the kind of view.
            Workspace::Stimulus => {
                let messages = app.state.workbench.messages();
                app.state
                    .design
                    .selected_stimulus_definition
                    .as_deref()
                    .filter(|name| {
                        app.state
                            .model
                            .workspace
                            .content
                            .stimulus_library
                            .by_name(name)
                            .is_some()
                    })
                    .map_or_else(
                        || messages.text(MessageId::StimulusLibraryTitle),
                        |name| {
                            messages.format(MessageId::StimulusLibraryTitleOf, &[("name", name)])
                        },
                    )
            }
            Workspace::Results => "Results".to_owned(),
            Workspace::Verify => workspace.label().to_owned(),
            Workspace::Models => workspace.label().to_owned(),
            Workspace::Netlist => code_title_cell(
                &app.state.model,
                &app.state.code.netlist,
                app.state.workbench.messages(),
            ),
        }
    }

    fn account_holder(&self) -> Option<String> {
        CloudSessionPort::account_holder(&self.cloud)
    }

    fn rail_entry(&self, workspace: Workspace) -> RailEntry<RSpiceApp> {
        use rspice_app_results::workbench::chrome::activity_rail::results::{
            mark_results_seen, unseen_result_count,
        };

        match workspace {
            // Results not yet seen badge the button, and showing Results is
            // seeing them.
            Workspace::Results => RailEntry {
                badge: Some(|app, active| {
                    unseen_result_count(
                        app.state.results.results_seen_version,
                        &app.state.model.simulation,
                        Workspace::Results,
                        active,
                    )
                }),
                on_visible: Some(|app| {
                    mark_results_seen(
                        &mut app.state.results.results_seen_version,
                        &app.state.model.simulation,
                    )
                }),
            },
            _ => RailEntry {
                badge: None,
                on_visible: None,
            },
        }
    }

    fn status_frame(&mut self, ctx: &egui::Context) -> status_order::StatusReadings {
        let availability = self.simulation_controller.engine_availability();
        status_order::status_readings(&mut self.state, availability, ctx)
    }

    fn status_cells(&self) -> &'static [StatusCell<RSpiceApp>] {
        status_order::STATUS_ORDER
    }

    fn command_registry(&self) -> &'static Registry {
        command_registry()
    }

    fn availability(&self, key: CommandKey) -> CommandAvailability {
        self.command_availability(key)
    }

    fn is_enabled(&self, key: CommandKey) -> bool {
        self.command_key_enabled(key)
    }

    fn checked(&self, key: CommandKey) -> Option<bool> {
        self.command_checked(key)
    }

    fn label(&self, key: CommandKey) -> &'static str {
        // Update pins names the drawing it takes the pins from, so every
        // place the command is shown says which one.
        if key
            == rspice_app_design::workbench::design::commands::DesignCommand::SymbolUpdatePinsFromContract.key()
        {
            let model = &self.state.model;
            return rspice_app_design::workbench::design::commands::update_pins_label(
                model.symbol_contract_source(&model.workspace.content.active_view),
            );
        }
        // Place in <schematic> names the schematic it places in.
        if key == rspice_app_code::workbench::code::commands::SourceCommand::VerilogAPlace.key() {
            return rspice_app_code::workbench::code::veriloga_place_label(
                &self.state.model,
                &self.state.code.source_editing.veriloga,
                self.state.workbench.messages(),
            );
        }
        features::spec(key).map_or_else(|| command_registry().label(key), |spec| spec.label)
    }

    fn menu_label(&self, key: CommandKey) -> std::borrow::Cow<'static, str> {
        if let Some(command) = WorkbenchCommand::from_key(key) {
            return crate::workbench::commands::workbench_menu_label(command, self);
        }
        if key == ShellCommand::RepeatLastCommand.key() {
            return crate::workbench::commands::repeat_menu_label(self);
        }
        // A plot from the source editor names the vector it plots.
        if let Some(label) = rspice_app_code::workbench::code::source_menu_label(
            key,
            &self.state.model,
            &self.state.code.netlist,
            self.state.workbench.messages(),
        ) {
            return label.into();
        }
        self.label(key).into()
    }

    fn shortcut_label(
        &self,
        key: CommandKey,
        platform: CommandPlatform,
        os: OperatingSystem,
    ) -> String {
        // Over a source editor Zoom in and Zoom out are the editor's own
        // keys: the canvas's bare + and - type there.
        if self.state.workbench.active_source_editor.is_some() {
            let editor_key = if key == ids::ZOOM_IN {
                Some(egui::Key::Equals)
            } else if key == ids::ZOOM_OUT {
                Some(egui::Key::Minus)
            } else {
                None
            };
            if let Some(editor_key) = editor_key {
                return rspice_app_state::state::shortcuts::ShortcutStroke::new(
                    editor_key, true, false, false,
                )
                .display_label_for(os);
            }
        }
        self.state
            .model
            .preferences
            .shortcuts()
            .resolved_label(&CommandRegistry, key, platform, os)
    }

    fn execute(&mut self, key: CommandKey) {
        self.execute_command_key(key);
    }

    fn command_icon(&self, key: CommandKey) -> Option<WorkbenchIcon> {
        WorkbenchCommand::from_key(key)
            .map_or_else(|| menus::feature_command_icon(key), menus::command_icon)
    }

    fn palette_icon(&self, key: CommandKey) -> Option<Icon> {
        ShellCommand::from_key(key).map_or_else(
            || palette_icons::feature_palette_icon(key),
            palette_icons::palette_icon,
        )
    }

    fn menu_place(
        &self,
        key: CommandKey,
    ) -> Option<rspice_app_workbench::workbench::framework::host::MenuPlace> {
        application_menus::ALL_MENUS.into_iter().find_map(|menu| {
            rspice_app_workbench::workbench::chrome::title_bar::menu_entries::submenu_of(
                application_menu_entries(menu),
                key,
            )
            .map(|submenu| {
                rspice_app_workbench::workbench::framework::host::MenuPlace {
                    menu: menu.label(),
                    submenu,
                }
            })
        })
    }

    fn open_workspace(&self, workspace: Workspace) -> CommandKey {
        ShellCommand::OpenWorkspace(workspace).key()
    }

    fn menu_entries(&self, menu: ApplicationMenu) -> &'static [MenuEntry] {
        application_menu_entries(menu)
    }

    fn compact_menu(&self) -> &'static [MenuEntry] {
        COMPACT_MENU
    }

    fn application_menu(&self) -> &'static [MenuEntry] {
        APPLICATION_MENU
    }

    fn source_editor_menu(&self) -> &'static [MenuEntry] {
        SOURCE_EDITOR_MENU
    }

    fn validate_commands(&self) -> Result<(), String> {
        let mut keys = Vec::new();
        for menu in application_menus::ALL_MENUS {
            menu_keys(application_menu_entries(menu), &mut keys);
        }
        menu_keys(COMPACT_MENU, &mut keys);
        menu_keys(APPLICATION_MENU, &mut keys);
        menu_keys(SOURCE_EDITOR_MENU, &mut keys);
        command_registry().validate(
            ids::named()
                .chain(keys.into_iter().map(|key| ("a menu", key)))
                .chain(rspice_app_settings::workbench::settings::named_command_keys()),
        )
    }

    fn perform_notification_action(&mut self, action: NotificationAction) {
        ResultsFeature::perform_notification_action(&mut features::cx(self), action);
        self.after_contribution();
    }

    fn open_run_log(&mut self, run_sequence: u64) {
        rspice_app_results::workbench::commands::result_navigation::open_run_log(
            &self.state.model,
            &mut self.state.workbench,
            run_sequence,
        );
    }

    fn simulation_input_changed(&mut self) {
        self.invalidate_simulation_preflight();
    }
}

impl ProblemsHost for AppState {
    fn apply_quick_fix(&mut self, finding: uuid::Uuid) -> Result<String, String> {
        // Add file… asks for the file before anything changes.
        if let Some(request) =
            rspice_app_code::workbench::documents::netlist_document::language::add_file_request_for_finding(
                &self.code.netlist,
                finding,
            )
        {
            return self.add_deck_file(request);
        }
        rspice_app_code::workbench::documents::netlist_document::language::apply_quick_fix_for_finding(
            &mut self.model,
            &mut self.code.netlist,
            finding, self.workbench.messages(),
        )
    }
}

impl ConsoleHost for AppState {
    fn model(&self) -> &Model {
        &self.model
    }

    fn model_mut(&mut self) -> &mut Model {
        &mut self.model
    }

    fn workbench(&self) -> &WorkbenchSession {
        &self.workbench
    }

    fn workbench_mut(&mut self) -> &mut WorkbenchSession {
        &mut self.workbench
    }

    fn jump_to_log_anchor(&mut self, anchor: LogAnchor) {
        AppState::jump_to_log_anchor(self, anchor);
    }

    fn log_anchor_refusal(&self, anchor: &LogAnchor) -> Option<String> {
        rspice_app_design::workbench::app::actions::workspace::log_anchor_refusal(
            &self.model,
            anchor,
        )
    }

    fn diagnostic_route_refusal(&self, route: &DiagnosticRoute) -> Option<String> {
        crate::workbench::diagnostic_routes::route_refusal(self, route)
    }

    fn quick_fix_refusal(&self, finding: uuid::Uuid) -> Option<String> {
        crate::workbench::diagnostic_routes::quick_fix_refusal(self, finding)
    }

    fn waive_finding(&mut self, target: &WaiverTarget, reason: &str) -> Result<(), String> {
        AppState::waive_finding(self, target, reason)
    }

    fn remove_finding_waiver(&mut self, target: &WaiverTarget) -> Result<(), String> {
        AppState::remove_finding_waiver(self, target)
    }

    fn offers_cursors(&self) -> bool {
        rspice_app_results::workbench::documents::result_document::waves::offers_cursors(
            self.results_reads(),
        )
    }

    fn cursors_page(&mut self, ui: &mut egui::Ui) {
        rspice_app_results::workbench::documents::result_document::waves::cursors_page(
            ui,
            &mut self.results_parts(),
        );
    }

    fn offers_calculator(&self) -> bool {
        self.workbench.workspace == rspice_app_state::workbench::workspace::Workspace::Results
    }

    fn calculator_page(&mut self, ui: &mut egui::Ui) {
        // The panel stands beside the parts it reads and plots into.
        let mut panel = std::mem::take(&mut self.results.calculator_panel);
        rspice_app_results::workbench::results::calculator::dock_page(
            ui,
            &mut panel,
            &mut self.results_parts(),
        );
        self.results.calculator_panel = panel;
    }

    fn offers_page_plot(&self) -> bool {
        use rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId;
        let workbench = &self.workbench;
        workbench.workspace == Workspace::Verify
            && workbench.current_route().surface_id()
                == SurfaceId::from_workspace(Workspace::Verify)
            && rspice_app_simulate::workbench::surfaces::verify::reference_plot_offered(
                &self.simulate,
            )
    }

    fn plot_status(&mut self) -> Option<rspice_results_ui::operational::ResultOperationalStatus> {
        if self.offers_page_plot() {
            return None;
        }
        rspice_app_results::workbench::documents::result_document::plot_page_status(
            &mut self.results_parts(),
        )
    }

    fn plot_page(
        &mut self,
        ui: &mut egui::Ui,
        run_plan: rspice_app_workbench::workbench::framework::command_registry::CommandAvailability,
    ) {
        if self.offers_page_plot() {
            rspice_app_simulate::workbench::surfaces::verify::show_reference_plot(
                ui,
                &self.model,
                &mut self.simulate,
            );
            return;
        }
        // A press on the page gives it the window's keys and the Inspector;
        // one anywhere else in the window takes the keys back.
        let press = ui.input(|input| {
            input
                .pointer
                .any_pressed()
                .then(|| input.pointer.press_origin())
                .flatten()
        });
        let selection = &self.model.schematic.session.editor.selection;
        let had_inspector = self.workbench.plot_has_inspector(selection);
        self.workbench
            .note_plot_page_press(ui.max_rect(), press, selection);
        // The field being typed in the Inspector is finished as the plot
        // takes the Inspector, as leaving the field for the canvas finishes it.
        if !had_inspector
            && self
                .workbench
                .plot_has_inspector(&self.model.schematic.session.editor.selection)
        {
            rspice_app_design::workbench::app::actions::workspace::leave_inline_field(
                &mut self.model,
                &mut self.workbench,
            );
        }
        rspice_app_results::workbench::documents::result_document::show_plot_page(
            ui,
            &mut self.results_parts().with_run_plan(run_plan),
        );
    }

    fn measurements_page(&mut self, ui: &mut egui::Ui) -> bool {
        rspice_app_results::workbench::documents::result_document::waves::measurements_page(
            ui,
            &mut self.results_parts(),
        )
    }

    fn measurements_count(&self) -> Option<usize> {
        rspice_app_results::workbench::documents::result_document::waves::measurements_count(
            self.results_reads(),
        )
    }
}

impl WorkbenchHost for RSpiceApp {
    type Session = AppState;

    fn session(&self) -> &AppState {
        &self.state
    }

    fn session_mut(&mut self) -> &mut AppState {
        &mut self.state
    }

    fn workbench(&self) -> &WorkbenchSession {
        &self.state.workbench
    }

    fn workbench_mut(&mut self) -> &mut WorkbenchSession {
        &mut self.state.workbench
    }

    fn model(&self) -> &Model {
        &self.state.model
    }

    fn model_mut(&mut self) -> &mut Model {
        &mut self.state.model
    }

    fn platform(&self) -> &PlatformState {
        &self.state.platform
    }

    fn run_preparing(&self) -> bool {
        self.state.runs.preflight.checking.is_some()
            || self.state.runs.preparing_deck.is_some()
            || self.state.runs.preflight.holds_run()
    }

    fn application_modal_open(&self) -> bool {
        self.state.application_modal_open()
    }

    fn title_has_unsaved_work(&self) -> bool {
        let state = &self.state;
        let project_dirty = state.platform.project_lifecycle.is_open() &&
            (state.model.schematic.session.is_dirty ||
                rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes(state));
        project_dirty
            || state.external_work()
            || self.model_draft_unsaved()
            || self.unapplied_configuration_edits().is_some()
    }

    fn model_draft_unsaved(&self) -> bool {
        ModelsPort::model_editor_has_unsaved_changes(&*self.state.models)
    }

    fn unapplied_configuration_edits(&self) -> Option<String> {
        self.state
            .project
            .configuration
            .unapplied_edits(&self.state.model.workspace.content.configuration_sets)
    }

    fn open_cell_view(&mut self, reference: CellViewRef) {
        self.state.open_workspace_view(reference);
    }

    fn open_recent_file(
        &mut self,
        recent: rspice_app_services::services::recent_files::RecentFile,
    ) {
        RSpiceApp::open_recent_file(self, recent);
    }

    fn show_catalog_model(&mut self, library: &str, model: String) {
        ModelsFeature::reveal_model(&mut features::cx(self), library, model);
    }

    fn show_signal(&mut self, run_index: usize, analysis_index: usize, waveform_index: usize) {
        let state = &mut self.state;
        state.model.simulation.select_run(run_index);
        state.model.simulation.select_analysis(analysis_index);
        // The run stays as it was solved: the signal is plotted on the view
        // that draws it, which keeps it from the next frame on.
        if let Some(run) = state.model.simulation.retained.runs.get(run_index)
            && let Some(analysis) = run.analyses.get(analysis_index)
            && let Some(waveform) = analysis.waveforms.get(waveform_index)
        {
            let key = rspice_results::result_presentation::SourceWaveformPresentationKey::new(
                rspice_results::result_presentation::AnalysisPresentationKey::new(
                    run.dataset_id,
                    analysis,
                ),
                waveform.name.clone(),
            );
            state
                .results
                .results
                .reveal_waveforms([(key, waveform.visible)]);
        }
        state.results.results.session.viewer =
            rspice_results::result_presentation::ResultViewer::Waves;
        state
            .results
            .results
            .restore_analysis_strip(&state.model.simulation, analysis_index);
        state.results.results.session.maximized_strip = None;
        state
            .workbench
            .activate(rspice_app_state::workbench::workspace::Workspace::Results);
    }
}

impl ConfirmationHost for RSpiceApp {
    fn answer_confirmation(&mut self, response: ConfirmationResponse) {
        self.handle_confirmation_response(response);
    }

    fn revert_active_document(&mut self, token: &RevertReviewToken) {
        self.state.confirm_revert_active_document(token);
    }

    fn close_project_after_save(&mut self, destination: ProjectCloseDestination) {
        self.begin_close_project_after_save(destination);
    }

    fn close_project_discarding(&mut self, destination: ProjectCloseDestination) {
        self.state.close_project_discard(destination);
    }

    #[cfg(target_arch = "wasm32")]
    fn pending_browser_file_operation(&self) -> Option<String> {
        rspice_app_project::workbench::workflows::project_workflow::browser_file_operation_label(
            &self.state.platform,
        )
    }

    #[cfg(target_arch = "wasm32")]
    fn cancel_browser_file_operation(&mut self) {
        rspice_app_project::workbench::workflows::project_workflow::cancel_pending_browser_file_operation(
            &mut self.state.platform,
            &mut self.state.workbench,
        );
    }
}

impl DocumentHost for AppState {
    type WorkspaceKey = Workspace;
    type DocumentId = WorkspaceDocumentId;
    type Document = WorkspaceDocument;

    fn workspace_documents(&self, workspace: Workspace) -> Vec<WorkspaceDocument> {
        use rspice_app_code::workbench::chrome::document_bar::code::netlist_workspace_documents;
        use rspice_app_design::workbench::chrome::document_bar::design::design_documents;
        use rspice_app_models::workbench::chrome::document_bar::models::models_documents;
        use rspice_app_project::workbench::chrome::document_bar::project::project_documents;
        use rspice_app_results::workbench::chrome::document_bar::results::result_documents;
        use rspice_app_simulate::workbench::chrome::document_bar::simulate::verification_documents;

        let state = self;
        match workspace {
            Workspace::Project => project_documents(),
            Workspace::Design => design_documents(&state.model),
            // Simulate's pages are its navigator's rows; a tab naming the
            // test would be a document nothing opens or closes.
            Workspace::Simulate => Vec::new(),
            // The library is one project-owned record, and the shell has no
            // document identity for it yet — the instrument that edits a
            // definition is what will open one. Naming a tab here before that
            // exists would put a document in the window session that nothing can
            // detach, close, or save.
            Workspace::Stimulus => Vec::new(),
            Workspace::Results => result_documents(state.results_reads()),
            Workspace::Verify => verification_documents(),
            Workspace::Models => models_documents(),
            Workspace::Netlist => netlist_workspace_documents(
                state
                    .code
                    .netlist_tabs(&state.model, state.workbench.messages()),
            ),
        }
    }

    fn page_document(&self, workspace: Workspace) -> Option<WorkspaceDocumentId> {
        use rspice_app_code::workbench::chrome::document_bar::code::active_netlist_document_id;

        match workspace {
            Workspace::Design => Some(WorkspaceDocumentId::CellView(
                self.model.workspace.content.active_view.clone(),
            )),
            Workspace::Netlist => active_netlist_document_id(&self.model, &self.code.netlist),
            _ => None,
        }
    }

    fn activate_owned_document(&mut self, document: &WorkspaceDocumentId) -> bool {
        use rspice_app_code::workbench::chrome::document_bar::code::{
            activate_generated_netlist, activate_netlist_comparison, activate_netlist_dependency,
            activate_netlist_run_input, activate_owned_netlist,
        };
        use rspice_app_design::workbench::chrome::document_bar::design::activate_cell_view;
        use rspice_app_results::workbench::chrome::document_bar::results::{
            activate_result_dataset, activate_visualization_document,
        };

        let state = self;
        match document {
            WorkspaceDocumentId::CellView(reference) => activate_cell_view(
                &mut state.design.navigation_parts(
                    &mut state.model,
                    &mut state.workbench,
                    &state.runs,
                ),
                reference,
            ),
            WorkspaceDocumentId::VisualizationDocument(document_id) => {
                activate_visualization_document(&mut state.results_parts(), document_id)
            }
            WorkspaceDocumentId::ResultDataset(dataset_id) => {
                activate_result_dataset(&mut state.results_parts(), dataset_id)
            }
            WorkspaceDocumentId::NetlistGenerated(document_id) => {
                activate_generated_netlist(&mut state.model, &mut state.code.netlist, document_id)
            }
            WorkspaceDocumentId::NetlistOwned(document_id) => {
                activate_owned_netlist(&mut state.model, &mut state.code.netlist, document_id)
            }
            WorkspaceDocumentId::NetlistDependency {
                root,
                logical_identity,
            } => activate_netlist_dependency(
                &mut state.model,
                &mut state.code.netlist,
                &mut state.code.netlist_open_documents,
                root,
                logical_identity,
                state.workbench.messages(),
            ),
            WorkspaceDocumentId::NetlistComparison => {
                activate_netlist_comparison(&mut state.model, &mut state.code.netlist)
            }
            WorkspaceDocumentId::NetlistRunInput { run, point } => activate_netlist_run_input(
                &mut state.model,
                &mut state.code.netlist,
                &state.runs,
                *run,
                *point,
            ),
            WorkspaceDocumentId::Project
            | WorkspaceDocumentId::SimulationPlan
            | WorkspaceDocumentId::Verification
            | WorkspaceDocumentId::Models
            | WorkspaceDocumentId::NetlistSource => true,
        }
    }

    fn close_owned_document(&mut self, document: &WorkspaceDocumentId) -> Option<bool> {
        let state = self;
        match document {
            // A cell view closes as the view that shows, so it is brought
            // forward first.
            WorkspaceDocumentId::CellView(_) => Some(
                rspice_app_workbench::workbench::chrome::document_bar::activate_document_by_id(
                    state, document,
                ) && state.close_active_document(),
            ),
            // A tab with unsaved work in the files behind it stays until the
            // reader answers Save, Don't save or Cancel.
            WorkspaceDocumentId::NetlistDependency { .. }
            | WorkspaceDocumentId::NetlistOwned(_)
                if state.keeps_tab_to_ask(document) =>
            {
                Some(false)
            }
            WorkspaceDocumentId::NetlistDependency { .. } => {
                rspice_app_code::workbench::chrome::document_bar::code::close_netlist_dependency(
                    &mut state.code.netlist_open_documents,
                    document,
                );
                None
            }
            WorkspaceDocumentId::NetlistOwned(tab) => {
                rspice_app_code::workbench::chrome::document_bar::code::close_netlist_deck(
                    &mut state.model,
                    &mut state.code.netlist,
                    &mut state.code.netlist_open_documents,
                    tab,
                );
                None
            }
            // The generated netlist's tab is listed while the page holds it
            // open, so its closing is the page's.
            WorkspaceDocumentId::NetlistGenerated(_) => {
                rspice_app_code::workbench::chrome::document_bar::code::close_netlist_generated(
                    &mut state.code.netlist,
                );
                Some(true)
            }
            WorkspaceDocumentId::NetlistRunInput { .. } => {
                rspice_app_code::workbench::chrome::document_bar::code::close_netlist_run_input(
                    &mut state.model,
                    &mut state.code.netlist,
                    &mut state.code.netlist_open_documents,
                    state.workbench.messages(),
                );
                None
            }
            WorkspaceDocumentId::NetlistComparison => {
                rspice_app_code::workbench::chrome::document_bar::code::close_netlist_comparison(
                    &mut state.model,
                    &mut state.code.netlist,
                    &mut state.code.netlist_open_documents,
                    state.workbench.messages(),
                );
                None
            }
            _ => None,
        }
    }

    fn commit_pending_edit(&mut self) -> bool {
        self.commit_pending_inspector_edit()
    }
}

/// A field typed in the Stimulus Library and not committed is the stimulus's
/// once the reader is working in another workspace: the first frame another
/// workspace draws commits it, as leaving the field would have. Whatever
/// moved the reader on, a rail press, a shortcut or a command that opened
/// another workspace, what was typed is in the project.
fn settle_left_stimulus_field(app: &mut RSpiceApp) {
    if app.state.design.stimulus_editor.pending_field().is_some() {
        app.state.commit_pending_stimulus_field();
    }
}

/// Settle what the page of Design's dock the reader just left still holds,
/// the first pass the other page draws: an inspector value typed and not
/// entered is applied, or set aside with its reason, as moving to another
/// field does, and a value open on the Setup page commits as Tab commits it.
/// Neither page draws the other's fields, so nothing else would settle them,
/// and a value left pending landed later and out of order: at the next Run,
/// or folded into an Undo.
fn settle_left_dock_page(app: &mut RSpiceApp) {
    let page = app.state.workbench.design_dock_page;
    let left = app.state.design.dock_page_drawn.replace(page);
    match left {
        Some(DesignDockPage::Inspector) if page == DesignDockPage::Setup => {
            rspice_app_design::workbench::app::actions::workspace::leave_inline_field(
                &mut app.state.model,
                &mut app.state.workbench,
            );
        }
        Some(DesignDockPage::Setup) if page == DesignDockPage::Inspector => {
            SimulateFeature::commit_open_drafts(&mut features::cx(app));
        }
        _ => {}
    }
}

/// The any-workspace inspector section applies: a trace is selected on the
/// dock's Plot page under the schematic, which shows, and the inspector reads
/// it. The Inspector edits what the reader pressed last, the drawing or the
/// plot, as the property editors of Virtuoso and ADS follow the window
/// clicked last: a press on the plot gives it the trace, and a press on the
/// drawing, Sheet properties or a new selection on the drawing takes it back.
/// A probe or the net inspector's Plot press selects a trace without taking
/// the inspector from the drawing.
fn plotted_trace_is_inspected(app: &RSpiceApp) -> bool {
    app.state.workbench.workspace == Workspace::Design
        && app
            .state
            .workbench
            .plot_has_inspector(&app.state.model.schematic.session.editor.selection)
        && app.state.workbench.offers_plot_page(
            app.state.platform.project_lifecycle.is_open(),
            app.state
                .model
                .simulation
                .retained
                .has_retained_result_dataset(),
        )
        && app.state.workbench.dock_shows(
            rspice_app_workbench::workbench::state::workbench_session::ConsolePage::Plot,
        )
        && app
            .state
            .results
            .results
            .valid_selected_trace(&app.state.model.simulation)
            .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_answers_every_key_the_menus_and_the_framework_name() {
        assert_eq!(RSpiceApp::test_instance().validate_commands(), Ok(()));
    }

    /// Each key framework code names by an id is the key of the command the
    /// id is named for.
    #[test]
    fn each_framework_id_names_its_command() {
        for (id, command) in [
            (ids::CLEAR_CONSOLE, ShellCommand::ClearConsole),
            (ids::COMMAND_PALETTE, ShellCommand::CommandPalette),
            (
                ids::DESIGN_WORKSPACE,
                ShellCommand::OpenWorkspace(Workspace::Design),
            ),
            (ids::HELP_CENTER, ShellCommand::HelpCenter),
            (ids::LEGAL_PRIVACY, ShellCommand::LegalPrivacy),
            (
                ids::MODELS_WORKSPACE,
                ShellCommand::OpenWorkspace(Workspace::Models),
            ),
            (
                ids::NETLIST_WORKSPACE,
                ShellCommand::OpenWorkspace(Workspace::Netlist),
            ),
            (ids::OPEN_CONSOLE, ShellCommand::OpenConsole),
            (
                ids::PROJECT_WORKSPACE,
                ShellCommand::OpenWorkspace(Workspace::Project),
            ),
            (ids::RESET_LAYOUT, ShellCommand::ResetLayout),
            (
                ids::RESULTS_WORKSPACE,
                ShellCommand::OpenWorkspace(Workspace::Results),
            ),
            (
                ids::SIMULATE_WORKSPACE,
                ShellCommand::OpenWorkspace(Workspace::Simulate),
            ),
            (
                ids::STIMULUS_WORKSPACE,
                ShellCommand::OpenWorkspace(Workspace::Stimulus),
            ),
            (ids::SUPPORT_BUNDLE, ShellCommand::SupportBundle),
            (ids::TOGGLE_CONSOLE, ShellCommand::ToggleConsole),
            (
                ids::TOGGLE_CONSOLE_MAXIMIZED,
                ShellCommand::ToggleConsoleMaximized,
            ),
            (ids::TOGGLE_FULL_SCREEN, ShellCommand::ToggleFullScreen),
            (
                ids::VERIFY_WORKSPACE,
                ShellCommand::OpenWorkspace(Workspace::Verify),
            ),
        ] {
            assert_eq!(id, command.key(), "{command:?}");
            assert_eq!(ShellCommand::from_key(id), Some(command), "{command:?}");
        }
    }

    /// Each routed command the workbench declares is the one its key names,
    /// and no shell command answers to that key.
    #[test]
    fn each_workbench_key_names_its_routed_command() {
        for command in WorkbenchCommand::ALL {
            let key = command.key();
            assert_eq!(
                WorkbenchCommand::from_key(key),
                Some(command),
                "{command:?}"
            );
            assert_eq!(ShellCommand::from_key(key), None, "{command:?}");
        }
    }

    /// Each key framework code names by an id for a results command is the
    /// key that command declares.
    #[test]
    fn each_results_id_names_its_command() {
        use rspice_app_results::workbench::documents::result_document::ResultViewer;
        use rspice_app_results::workbench::results::commands::ResultsCommand;
        for (id, command) in [
            (ids::CALCULATOR, ResultsCommand::WaveformCalculator),
            (ids::EXPORT_RESULTS, ResultsCommand::ExportWaveformsCsv),
            (ids::FAMILY_SLICING, ResultsCommand::FamilySlicing),
            (ids::MEASUREMENT_LIBRARY, ResultsCommand::MeasurementLibrary),
            (ids::OPEN_RUN_IN_RESULTS, ResultsCommand::OpenRunInResults),
            (
                ids::RESULT_OPERATING_POINT,
                ResultsCommand::ResultViewer(ResultViewer::Op),
            ),
            (
                ids::RESULT_SWEEP,
                ResultsCommand::ResultViewer(ResultViewer::Sweep),
            ),
            (
                ids::RESULT_WAVEFORMS,
                ResultsCommand::ResultViewer(ResultViewer::Waves),
            ),
            (ids::SHOW_PLOT, ResultsCommand::ShowPlot),
        ] {
            assert_eq!(id, command.key(), "{command:?}");
            assert_eq!(ResultsCommand::from_key(id), Some(command), "{command:?}");
            assert_eq!(ShellCommand::from_key(id), None, "{command:?}");
        }
    }

    /// Each key framework code names by an id for a simulate command is the
    /// key that command declares.
    #[test]
    fn each_simulate_id_names_its_command() {
        use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
        use rspice_app_state::state::SimulationPage;
        for (id, command) in [
            (ids::RUN_SIMULATION, SimulateCommand::Run),
            (ids::STOP_SIMULATION, SimulateCommand::Stop),
            (ids::CHECK_AND_NETLIST, SimulateCommand::Check),
            (
                ids::SIMULATION_ANALYSES,
                SimulateCommand::Page(SimulationPage::Analyses),
            ),
        ] {
            assert_eq!(id, command.key(), "{command:?}");
            assert_eq!(SimulateCommand::from_key(id), Some(command), "{command:?}");
            assert_eq!(ShellCommand::from_key(id), None, "{command:?}");
        }
    }

    /// Each key framework code names by an id for a project command is the
    /// key that command declares.
    #[test]
    fn each_project_id_names_its_command() {
        use rspice_app_project::workbench::project::commands::ProjectCommand;
        for (id, command) in [
            (ids::NEW_CELL, ProjectCommand::NewCell),
            (ids::NEW_PROJECT, ProjectCommand::NewProject),
            (ids::PROJECT_LAUNCHER, ProjectCommand::ProjectLauncher),
            (ids::SAVE, ProjectCommand::Save),
        ] {
            assert_eq!(id, command.key(), "{command:?}");
            assert_eq!(ProjectCommand::from_key(id), Some(command), "{command:?}");
            assert_eq!(ShellCommand::from_key(id), None, "{command:?}");
        }
    }

    /// The key framework code names the account console by is the key the
    /// cloud feature's command declares.
    #[test]
    fn each_cloud_id_names_its_command() {
        use rspice_app_cloud::workbench::cloud::commands::CloudCommand;

        let command = CloudCommand::AccountOrganization;
        assert_eq!(ids::ACCOUNT_ORGANIZATION, command.key());
        assert_eq!(ShellCommand::from_key(ids::ACCOUNT_ORGANIZATION), None);
        assert_eq!(
            features::spec(ids::ACCOUNT_ORGANIZATION).map(|spec| spec.key),
            Some(command.key())
        );
    }

    /// A key no command declares is hidden.
    #[test]
    fn an_unknown_key_is_hidden() {
        let app = RSpiceApp::test_instance();
        assert_eq!(
            app.availability(CommandKey::new("no-such-command")),
            CommandAvailability::Hidden
        );
    }
}
