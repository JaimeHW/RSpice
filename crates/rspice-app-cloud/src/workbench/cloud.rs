//! The cloud feature: live sessions, published pages, the account window and
//! the update check.
//!
//! Its commands are answered and carried out in a [`Cx`] over the feature's
//! own slot, the model, the session and the platform services' state, and
//! the account service, live-session engine and publishing the feature runs,
//! which the application holds beside its state and lends with the context.

pub mod commands;

use crate::services::cloud_account::{CloudAccountAvailability, LIVE_COLLABORATION_FEATURE};
use crate::workbench::account_organization::{self, AccountConsoleParts};
use crate::workbench::app::dialogs::live_session::{
    LiveSessionParts, open_live_session_dialog, render_live_session_dialog,
};
use crate::workbench::app::dialogs::update_check::{open_update_check, render_update_check_dialog};
use crate::workbench::app_state::Model;
use crate::workbench::chrome::presence::{PresenceAction, PresenceReads, session_presence_cluster};
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec};
use crate::workbench::framework::dialogs::DialogKey;
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureRegistry, Reads,
};
use crate::workbench::live_session::CloudHandles;
use crate::workbench::publish;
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
    /// Draw the live session's presence in the title bar, touch-sized while
    /// `large_targets`, and carry out what the reader asked of it there.
    pub fn show_presence(cx: &mut Cx<'_, CloudFeature>, ui: &mut egui::Ui, large_targets: bool) {
        let reads = PresenceReads {
            account: &cx.own.account,
            engine: &cx.own.live_session,
            model: cx.model,
            workspace: cx.wb.workspace,
        };
        for action in session_presence_cluster(ui, &reads, large_targets) {
            match action {
                PresenceAction::OpenDialog => {
                    open_live_session_dialog(&mut cx.state.live_session, &mut cx.own.account);
                }
                PresenceAction::EndSession => cx.own.account.end_live_session(),
                PresenceAction::LeaveSession => cx.own.account.leave_live_session(),
                PresenceAction::RequestLease(doc) => cx.own.live_session.request_lease(&doc),
                PresenceAction::ReleaseLease(doc) => cx.own.live_session.release_lease(&doc),
            }
        }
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
/// order lists them by: the update check, the windows about published pages,
/// the live-session dialog and the account console.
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
        key: DialogKey("cloud.live_session"),
        is_open: |cloud| cloud.live_session.open,
        render: |cx, ctx| render_live_session_dialog(&mut live_session_parts(cx), ctx),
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

/// What the live-session dialog reads and writes, borrowed from the
/// feature's context.
fn live_session_parts<'a>(cx: &'a mut Cx<'_, CloudFeature>) -> LiveSessionParts<'a> {
    LiveSessionParts {
        dialog: &mut cx.state.live_session,
        account: &mut cx.own.account,
        engine: &mut cx.own.live_session,
        model: cx.model,
        platform: cx.platform,
        preflight: &mut cx.runs.preflight,
        outbox: &mut cx.wb.outbox,
    }
}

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
    /// than showing rows that are grey for good. Only the desktop application
    /// checks for updates.
    fn offered(self, reads: &Reads<'_, CloudFeature>) -> bool {
        match self {
            Self::LiveSession
            | Self::Publish
            | Self::PublishedPages
            | Self::OpenFromWeb
            | Self::AccountOrganization => {
                reads.own.account.availability() != CloudAccountAvailability::UnconfiguredBuild
            }
            Self::CheckForUpdates => checks_for_updates(),
        }
    }

    /// A live session needs a plan that includes live collaboration. The
    /// other windows open for everyone, and say themselves what an account
    /// or a plan is needed for.
    fn availability(self, reads: &Reads<'_, CloudFeature>) -> CommandAvailability {
        let account = &reads.own.account;
        match self {
            Self::Publish | Self::PublishedPages | Self::OpenFromWeb
                if account.availability() == CloudAccountAvailability::UnconfiguredBuild =>
            {
                CommandAvailability::Disabled("this build has no cloud endpoints pinned")
            }
            Self::LiveSession => match account.availability() {
                CloudAccountAvailability::UnconfiguredBuild => {
                    CommandAvailability::Disabled("this build has no cloud endpoints pinned")
                }
                CloudAccountAvailability::Native | CloudAccountAvailability::Browser
                    if account
                        .snapshot()
                        .cloud_feature_enabled(LIVE_COLLABORATION_FEATURE) =>
                {
                    CommandAvailability::Available
                }
                CloudAccountAvailability::Native | CloudAccountAvailability::Browser
                    if account.snapshot().signed_in() =>
                {
                    CommandAvailability::Disabled(
                        "the signed-in plan does not include live collaboration",
                    )
                }
                CloudAccountAvailability::Native | CloudAccountAvailability::Browser => {
                    CommandAvailability::Disabled("sign in to RSpice Cloud from the Account window")
                }
            },
            Self::Publish
            | Self::PublishedPages
            | Self::OpenFromWeb
            | Self::AccountOrganization
            | Self::CheckForUpdates => CommandAvailability::Available,
        }
    }

    fn execute(self, cx: &mut Cx<'_, CloudFeature>) {
        match self {
            Self::LiveSession => {
                open_live_session_dialog(&mut cx.state.live_session, &mut cx.own.account);
            }
            Self::Publish => publish::open(cx),
            Self::PublishedPages => publish::pages::open(cx),
            Self::OpenFromWeb => publish::open_from_web::open(cx),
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
