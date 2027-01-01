//! The cloud feature: live sessions, published pages, projects in the cloud,
//! the account window and the update check.
//!
//! Its commands are answered and carried out in a [`Cx`] over the feature's
//! own slot, the model, the session and the platform services' state, and
//! the account service, live session and publishing the feature runs,
//! which the application holds beside its state and lends with the context.

pub mod commands;

use crate::services::cloud_account::CloudAccountAvailability;
use crate::workbench::account_organization::{self, AccountConsoleParts};
use crate::workbench::app::dialogs::update_check::{open_update_check, render_update_check_dialog};
use crate::workbench::app_state::Model;
use crate::workbench::chrome::followed;
use crate::workbench::chrome::live_panel::{self, LivePanelParts};
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec};
use crate::workbench::framework::dialogs::DialogKey;
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureRegistry, Reads,
};
use crate::workbench::lifecycle::project_lifecycle::WorkingStamp;
use crate::workbench::live_session::{CloudHandles, Live};
use crate::workbench::publish;
use crate::workbench::saves::{self, Coming, Taken};
use crate::workbench::slots::CloudState;
use crate::workbench::state::WorkbenchSession;
use crate::workbench::{RouteTransitionSource, SurfaceId, SurfaceRoute};

use commands::{CloudCommand, checks_for_updates};

/// The cloud feature.
pub struct CloudFeature;

impl Feature for CloudFeature {
    type State = CloudState;
    type Session = WorkbenchSession;
    type Handles = CloudHandles;

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<CloudCommand>();
        registry.dialogs(DIALOGS);
    }
}

impl CloudFeature {
    /// Draw the live session's button in the title bar, touch-sized while
    /// `large_targets`, and its panel under the bar while that is open.
    pub fn show_presence(cx: &mut Cx<'_, CloudFeature>, ui: &mut egui::Ui, large_targets: bool) {
        let mut parts = LivePanelParts {
            panel: &mut cx.state.live_panel,
            account: &mut cx.own.account,
            live: &mut cx.own.live,
            model: cx.model,
            platform: cx.platform,
            preflight: &mut cx.runs.preflight,
            workbench: cx.wb,
        };
        live_panel::show(ui, &mut parts, large_targets);
    }

    /// Look at what the reader types before the window takes any of it: going
    /// on by oneself ends the following.
    pub fn begin_followed(ctx: &egui::Context, live: &Live) {
        followed::begin(ctx, live);
    }

    /// Draw over the window that it follows somebody in the live session. In a
    /// window without a status bar, who that is stands `above` its lower edge.
    pub fn show_followed(cx: &mut Cx<'_, CloudFeature>, ctx: &egui::Context, above: Option<f32>) {
        followed::show(ctx, &mut cx.own.live, above);
    }

    /// Draw whom the window follows at the start of its status bar, `ui`.
    pub fn show_whom_it_follows(cx: &mut Cx<'_, CloudFeature>, ui: &mut egui::Ui) {
        let height = ui.available_height();
        followed::show_in_bar(ui, &mut cx.own.live, height);
    }

    /// Close the live session's panel. The session goes on.
    pub fn close_live_panel(cx: &mut Cx<'_, CloudFeature>) {
        live_panel::close(&mut cx.state.live_panel, &mut cx.own.live);
    }

    /// Say what the account service settled since the last frame: a session
    /// it lost, a refusal and a failure to keep the session; and open the
    /// sign-in page it asked for.
    pub fn poll_account(cx: &mut Cx<'_, CloudFeature>, ctx: &egui::Context) {
        let account = &mut cx.own.account;
        if let Some(reason) = account.poll_for_lost_session() {
            cx.model
                .report_warning("Signed out of RSpice Cloud", reason);
        }
        if let Some(refusal) = account.take_local_error() {
            cx.model.report_failure("Not sent to RSpice Cloud", refusal);
        }
        if let Some(failure) = account.take_storage_failure() {
            cx.model.report_failure("Not kept on this device", failure);
        }
        if let Some(url) = account.take_browser_request() {
            open_sign_in_page(ctx, cx.model, url);
        }
    }

    /// Go on with the pages on their way, and say how one ended whose window
    /// is closed. Runs every frame.
    pub fn poll_publishing(cx: &mut Cx<'_, CloudFeature>, ctx: &egui::Context) {
        publish::poll(cx, ctx);
    }

    /// Go on with the projects on their way to the cloud and from it. Runs
    /// every frame.
    pub fn poll_saves(cx: &mut Cx<'_, CloudFeature>, ctx: &egui::Context) {
        saves::poll(cx, ctx);
    }

    /// The open project may go, as it is at `stamp`, for a version from the
    /// cloud. Returns that version once it is here.
    pub fn go_over(cx: &mut Cx<'_, CloudFeature>, stamp: WorkingStamp) -> Option<Coming> {
        saves::go_over(cx, stamp)
    }

    /// A version from the cloud is in the place of the open project and open,
    /// or a sentence says why not.
    pub fn went_over(cx: &mut Cx<'_, CloudFeature>, end: Result<Taken, String>) {
        saves::went_over(cx, end);
    }

    /// Ask what there is to ask about the project in front, which another
    /// computer saved or deleted, once `is_free` says that no other window is
    /// open. Runs every frame.
    pub fn ask_about_saves(cx: &mut Cx<'_, CloudFeature>, is_free: bool) {
        saves::ask_when_free(cx, is_free);
    }

    /// Open what the title bar tells of beside the project's name.
    pub fn open_title_note(cx: &mut Cx<'_, CloudFeature>) {
        saves::open_from_title(cx);
    }

    /// Open the project behind `link`, which came from outside RSpice.
    pub fn open_link(cx: &mut Cx<'_, CloudFeature>, link: String) {
        publish::open_from_web::open_link(cx, link);
    }
}

/// Open the sign-in page the account service asked for in a new tab.
#[cfg(not(target_arch = "wasm32"))]
fn open_sign_in_page(ctx: &egui::Context, _model: &mut Model, url: String) {
    ctx.open_url(egui::OpenUrl::new_tab(url));
}

/// Take this tab to the sign-in page the account service asked for, and say
/// so when the browser would not go.
#[cfg(target_arch = "wasm32")]
fn open_sign_in_page(_ctx: &egui::Context, model: &mut Model, url: String) {
    if web_sys::window()
        .and_then(|window| window.location().assign(&url).ok())
        .is_none()
    {
        model.report_failure(
            "Not signed in",
            "Sign-in failed: the browser did not open the sign-in page.",
        );
    }
}

/// The dialog steps the feature draws, under the keys the shell's dialog
/// order lists them by: the update check, the windows about published pages
/// and about projects in the cloud, and the account console.
const DIALOGS: &[FeatureDialog<CloudFeature>] = &[
    FeatureDialog {
        key: DialogKey("cloud.check_for_updates"),
        is_open: |cloud| cloud.update_check.open,
        render: |cx, ctx| render_update_check_dialog(&mut cx.state.update_check, ctx),
    },
    FeatureDialog {
        key: DialogKey("cloud.open_from_web"),
        is_open: |cloud| cloud.windows.open_from_web,
        render: publish::open_from_web::show,
    },
    FeatureDialog {
        key: DialogKey("cloud.published_pages"),
        is_open: |cloud| cloud.windows.pages,
        render: publish::pages::show,
    },
    FeatureDialog {
        key: DialogKey("cloud.publish"),
        is_open: |cloud| cloud.windows.publish,
        render: publish::show,
    },
    FeatureDialog {
        key: DialogKey("cloud.open_from_cloud"),
        is_open: |cloud| cloud.saves.open_from_cloud,
        render: saves::show_open_from_cloud,
    },
    FeatureDialog {
        key: DialogKey("cloud.save_to_cloud"),
        is_open: |cloud| cloud.saves.save_to_cloud,
        render: saves::show_save_to_cloud,
    },
    FeatureDialog {
        key: DialogKey("cloud.versions"),
        is_open: |cloud| cloud.saves.versions,
        render: saves::show_versions,
    },
    FeatureDialog {
        key: DialogKey("cloud.saves_question"),
        is_open: |cloud| cloud.saves.question,
        render: saves::show_question,
    },
    FeatureDialog {
        key: DialogKey("cloud.other_files"),
        is_open: |cloud| cloud.saves.other_files,
        render: saves::show_other_files,
    },
    // The console is open while its route is current. The route is the
    // shell's, and the dialog order's step asks it there; nothing in the
    // cloud's own state opens the console.
    FeatureDialog {
        key: DialogKey("cloud.account_organization"),
        is_open: |_| false,
        render: render_account_console,
    },
];

/// Draw the account window while its route is current.
fn render_account_console(cx: &mut Cx<'_, CloudFeature>, ctx: &egui::Context) {
    account_organization::show(
        ctx,
        &mut AccountConsoleParts {
            account: &mut cx.own.account,
            workbench: cx.wb,
        },
    );
}

impl CommandSet for CloudCommand {
    type Feature = CloudFeature;
    const REGISTERED: &'static [Self] = &Self::ALL;

    fn spec(self) -> CommandSpec {
        self.declared_spec()
    }

    /// A build with no cloud endpoints can never host a session, publish or
    /// sign in, whatever the reader does, so it offers none of them rather
    /// than showing rows that are grey for good. A project that is in the cloud
    /// has versions there in place of being saved there. Only the desktop
    /// application checks for updates.
    fn offered(self, reads: &Reads<'_, CloudFeature>) -> bool {
        let has_cloud =
            reads.own.account.availability() != CloudAccountAvailability::UnconfiguredBuild;
        match self {
            Self::LiveSession
            | Self::Publish
            | Self::PublishedPages
            | Self::OpenFromWeb
            | Self::OpenFromCloud
            | Self::AccountOrganization => has_cloud,
            Self::SaveToCloud => has_cloud && !reads.own.saves.is_in_the_cloud(),
            Self::CloudVersions => has_cloud && reads.own.saves.is_in_the_cloud(),
            Self::CheckForUpdates => checks_for_updates(),
        }
    }

    /// Every window opens for everyone, and says itself what an account or a
    /// plan is needed for. So does the live session's panel.
    fn availability(self, reads: &Reads<'_, CloudFeature>) -> CommandAvailability {
        let build = reads.own.account.availability();
        match self {
            Self::LiveSession
            | Self::Publish
            | Self::PublishedPages
            | Self::OpenFromWeb
            | Self::OpenFromCloud
            | Self::SaveToCloud
            | Self::CloudVersions
                if build == CloudAccountAvailability::UnconfiguredBuild =>
            {
                CommandAvailability::Disabled("this build has no cloud endpoints pinned")
            }
            Self::LiveSession
            | Self::Publish
            | Self::PublishedPages
            | Self::OpenFromWeb
            | Self::OpenFromCloud
            | Self::SaveToCloud
            | Self::CloudVersions
            | Self::AccountOrganization
            | Self::CheckForUpdates => CommandAvailability::Available,
        }
    }

    fn execute(self, cx: &mut Cx<'_, CloudFeature>) {
        match self {
            Self::LiveSession => cx.state.live_panel.show(),
            Self::Publish => publish::open(cx),
            Self::PublishedPages => publish::pages::open(cx),
            Self::OpenFromWeb => publish::open_from_web::open(cx),
            Self::OpenFromCloud => saves::open_projects(cx),
            Self::SaveToCloud => saves::open_save_to_cloud(cx),
            Self::CloudVersions => saves::open_versions(cx),
            Self::AccountOrganization => {
                cx.wb.navigate(
                    SurfaceRoute::surface(SurfaceId::AccountOrganization),
                    RouteTransitionSource::User,
                );
            }
            Self::CheckForUpdates => open_update_check(&mut cx.state.update_check),
        }
    }
}
