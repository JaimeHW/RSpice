//! The account this installation is signed in with, in a build with RSpice
//! Cloud.
//!
//! Every fact comes from the server-verified session of
//! `services::cloud_account`, and every action goes to it. A build with no
//! cloud endpoints has no account, so it offers no way here and its route
//! closes at once.

use egui::{Align2, Color32, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

use crate::services::cloud_account::{
    CloudAccountAvailability, CloudAccountService, CloudSessionPhase, CloudSessionSnapshot,
};
use crate::ui::{
    theme::{self, FontWeight},
    tokens::{self, Tokens},
    widgets::{
        Button, Dialog, DialogChoice, DialogSize, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem,
        paint_problem_mark,
    },
};
use crate::workbench::state::WorkbenchSession;

use super::design_system::elide_text;
use super::{RouteTransitionSource, SurfaceId, SurfaceRoute};

const ACCOUNT_TITLE: &str = "Account";
const ACCOUNT_DESCRIPTION: &str = "The account this installation is signed in with.";
/// Side inset of the body: the title's and the footer's, so the dialog has one
/// left edge.
const SECTION_INSET: f32 = 12.0;
const SECTION_TOP: f32 = 16.0;
const SECTION_BOTTOM: f32 = 16.0;
const AVATAR_SIZE: f32 = 40.0;
/// Below this body width the session's state moves under the account name.
const STATUS_STACK_WIDTH: f32 = 420.0;

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct IdentityModel {
    title: String,
    detail: String,
    note: String,
    initials: Option<String>,
    /// The session state, and whether it is one the reader should act on.
    ///
    /// Signed in and signing in are where the reader expects to be, so they
    /// are words alone. Only a state that wants attention carries a mark.
    status: (&'static str, Option<Problem>),
    error: Option<String>,
    actions: Vec<AccountAction>,
}

fn identity_model(cloud: &CloudSessionSnapshot) -> IdentityModel {
    match &cloud.phase {
        CloudSessionPhase::SignedOut { last_error } => IdentityModel {
            title: "Not signed in".to_owned(),
            detail: "Sign in to use web publishing and live collaboration.".to_owned(),
            note: "Signing in opens your browser; RSpice never sees your password.".to_owned(),
            initials: None,
            status: ("Local only", None),
            error: last_error.clone(),
            actions: vec![AccountAction::SignIn],
        },
        CloudSessionPhase::WaitingForBrowser => IdentityModel {
            title: "Finish signing in".to_owned(),
            detail: "Complete sign-in in the browser window RSpice opened.".to_owned(),
            note: "Nothing changes here until the browser hands the sign-in back.".to_owned(),
            initials: None,
            status: ("Signing in", None),
            error: None,
            actions: vec![AccountAction::ReopenSignInPage, AccountAction::CancelSignIn],
        },
        CloudSessionPhase::ExchangingTokens | CloudSessionPhase::Bootstrapping => IdentityModel {
            title: "Signing in\u{2026}".to_owned(),
            detail: "Setting up your account session.".to_owned(),
            note: String::new(),
            initials: None,
            status: ("Signing in", None),
            error: None,
            actions: Vec::new(),
        },
        CloudSessionPhase::Active => {
            let (title, detail) = identity_lines(cloud);
            IdentityModel {
                initials: initials(&title),
                note: cloud
                    .verified_at
                    .as_deref()
                    .map(|stamp| format!("Account verified {}", humanize_stamp(stamp)))
                    .unwrap_or_default(),
                title,
                detail,
                status: ("Signed in", None),
                error: None,
                actions: vec![AccountAction::RefreshSession, AccountAction::SignOut],
            }
        }
        CloudSessionPhase::Offline => {
            let (title, detail) = identity_lines(cloud);
            IdentityModel {
                initials: initials(&title),
                title,
                detail,
                note: "RSpice Cloud cannot be reached. RSpice keeps trying.".to_owned(),
                status: ("Offline", Some(Problem::Warning)),
                error: None,
                actions: vec![AccountAction::RefreshSession, AccountAction::SignOut],
            }
        }
    }
}

fn identity_lines(cloud: &CloudSessionSnapshot) -> (String, String) {
    let principal = cloud.principal.as_ref();
    let display_name = principal.and_then(|principal| principal.display_name.clone());
    let email = principal.and_then(|principal| principal.email.clone());
    match (display_name, email) {
        (Some(name), Some(email)) => (name, email),
        (Some(name), None) => (name, String::new()),
        (None, Some(email)) => (email, String::new()),
        (None, None) => ("Signed in".to_owned(), String::new()),
    }
}

/// `2026-08-06T13:41:00Z` → `2026-08-06`; anything unparsable passes through.
fn humanize_stamp(stamp: &str) -> String {
    match stamp.split_once('T') {
        Some((date, _)) if date.len() == 10 => date.to_owned(),
        _ => stamp.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountAction {
    SignIn,
    ReopenSignInPage,
    CancelSignIn,
    SignOut,
    RefreshSession,
}

impl AccountAction {
    const fn label(self) -> &'static str {
        match self {
            Self::SignIn => "Sign in\u{2026}",
            Self::ReopenSignInPage => "Open sign-in page again",
            Self::CancelSignIn => "Cancel",
            Self::SignOut => "Sign out",
            Self::RefreshSession => "Refresh",
        }
    }

    /// The one action a section leads with.
    const fn is_primary(self) -> bool {
        matches!(self, Self::SignIn)
    }
}

/// What the account window reads and writes: the account service, and the
/// session whose route it is drawn on.
pub struct AccountConsoleParts<'a> {
    pub account: &'a mut CloudAccountService,
    pub workbench: &'a mut WorkbenchSession,
}

/// Carry out `action`.
pub fn execute_action(account: &mut CloudAccountService, action: AccountAction) {
    match action {
        AccountAction::SignIn => account.sign_in(),
        AccountAction::ReopenSignInPage => account.reopen_sign_in_page(),
        AccountAction::CancelSignIn => account.cancel_sign_in(),
        AccountAction::SignOut => account.sign_out(),
        AccountAction::RefreshSession => account.refresh(),
    }
}

// ---------------------------------------------------------------------------
// Routing
// ---------------------------------------------------------------------------

/// Draw the window while its route is current. A link can name the route in
/// a build with no cloud, which has no account to show: it goes back to the
/// workspace instead.
pub fn show(ctx: &egui::Context, parts: &mut AccountConsoleParts<'_>) {
    if parts.workbench.current_route().surface_id() != SurfaceId::AccountOrganization {
        return;
    }
    if parts.account.availability() == CloudAccountAvailability::UnconfiguredBuild {
        close_to_source(parts.workbench);
        return;
    }

    let identity = identity_model(parts.account.snapshot());
    let mut requested_action = None;
    let choice = Dialog::new(ACCOUNT_TITLE, "Close")
        .description(ACCOUNT_DESCRIPTION)
        .size(DialogSize::AccountManager)
        .flush_body()
        // The body ends where the footer's buttons do, not a bar's width in.
        .overlay_scrollbar()
        .show(ctx, |ui| {
            identity_section(ui, &identity, &mut requested_action);
        });

    if choice != DialogChoice::None {
        close_to_source(parts.workbench);
    } else if let Some(action) = requested_action {
        execute_action(parts.account, action);
    }
}

pub fn close_to_source(workbench: &mut WorkbenchSession) {
    if workbench
        .navigate_back(RouteTransitionSource::User)
        .is_some()
    {
        return;
    }
    let fallback = SurfaceRoute::surface(SurfaceId::from_workspace(workbench.workspace));
    workbench.replace_route(fallback, RouteTransitionSource::User);
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Run `body` inside one section's inset, with its vertical breathing room.
fn section<R>(ui: &mut Ui, body: impl FnOnce(&mut Ui, f32) -> R) -> R {
    ui.add_space(SECTION_TOP);
    let width = (ui.available_width() - 2.0 * SECTION_INSET).max(1.0);
    let output = ui
        .horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(SECTION_INSET);
            ui.allocate_ui_with_layout(
                vec2(width, 1.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    body(ui, width)
                },
            )
            .inner
        })
        .inner;
    ui.add_space(SECTION_BOTTOM);
    output
}

fn identity_section(ui: &mut Ui, identity: &IdentityModel, requested: &mut Option<AccountAction>) {
    let tokens = Tokens::get(ui.ctx());
    section(ui, |ui, width| {
        let status_font = theme::sans(tokens::FS_1, FontWeight::Medium);
        let status_mark = identity.status.1;
        let status_width = ui
            .painter()
            .layout_no_wrap(
                identity.status.0.to_owned(),
                status_font.clone(),
                tokens.color.text_dim,
            )
            .size()
            .x
            + if status_mark.is_some() {
                PROBLEM_MARK_ADVANCE
            } else {
                0.0
            };
        let text_left = AVATAR_SIZE + 14.0;
        // Narrow, the state takes its own line under the name rather than
        // squeezing the name and its sentences into a column beside it.
        let narrow = width < STATUS_STACK_WIDTH;
        let text_width = if narrow {
            width - text_left
        } else {
            width - text_left - status_width - 12.0
        }
        .max(1.0);
        let status_line = if narrow { 20.0 } else { 0.0 };

        let title_font = theme::sans(tokens::FS_4, FontWeight::SemiBold);
        let detail_font = theme::sans(tokens::FS_1, FontWeight::Regular);
        let detail = ui.painter().layout(
            identity.detail.clone(),
            detail_font.clone(),
            tokens.color.text_dim,
            text_width,
        );
        let note = (!identity.note.is_empty()).then(|| {
            ui.painter().layout(
                identity.note.clone(),
                detail_font,
                tokens.color.text_faint,
                text_width,
            )
        });
        let text_height = 22.0
            + status_line
            + if identity.detail.is_empty() {
                0.0
            } else {
                detail.size().y + 2.0
            }
            + note.as_ref().map_or(0.0, |note| note.size().y + 2.0);
        let (rect, response) =
            ui.allocate_exact_size(vec2(width, text_height.max(AVATAR_SIZE)), Sense::hover());
        avatar(
            ui,
            Rect::from_min_size(rect.left_top(), Vec2::splat(AVATAR_SIZE)),
            identity.initials.as_deref(),
        );
        let text_x = rect.left() + text_left;
        let title = elide_text(ui, &identity.title, &title_font, text_width);
        ui.painter().text(
            pos2(text_x, rect.top() + 1.0),
            Align2::LEFT_TOP,
            title,
            title_font,
            tokens.color.text,
        );
        let mut y = rect.top() + 24.0 + status_line;
        if !identity.detail.is_empty() {
            let height = detail.size().y;
            ui.painter()
                .galley(pos2(text_x, y), detail, tokens.color.text_dim);
            y += height + 2.0;
        }
        if let Some(note) = note {
            ui.painter()
                .galley(pos2(text_x, y), note, tokens.color.text_faint);
        }
        // The session state, in words: top-right, or under the name when
        // narrow. A mark leads it only when the state wants acting on —
        // signed in is where the reader expects to be, and a dot that is
        // green for it says nothing the word does not.
        let (mark_left, label_anchor, align) = if narrow {
            let center_y = rect.top() + 24.0 + 8.0;
            let mark_left = text_x;
            let text_left = if status_mark.is_some() {
                text_x + PROBLEM_MARK_ADVANCE
            } else {
                text_x
            };
            (mark_left, pos2(text_left, center_y), Align2::LEFT_CENTER)
        } else {
            let center_y = rect.top() + 11.0;
            (
                rect.right() - status_width,
                pos2(rect.right(), center_y),
                Align2::RIGHT_CENTER,
            )
        };
        let label = ui.painter().text(
            label_anchor,
            align,
            identity.status.0,
            status_font,
            tokens.color.text_dim,
        );
        if let Some(problem) = status_mark {
            paint_problem_mark(
                ui.painter(),
                Rect::from_min_size(
                    pos2(mark_left, label.center().y - PROBLEM_MARK_SIDE * 0.5),
                    Vec2::splat(PROBLEM_MARK_SIDE),
                ),
                problem,
            );
        }
        let announced = [
            identity.title.as_str(),
            identity.detail.as_str(),
            identity.note.as_str(),
            identity.status.0,
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announced)
        });

        if let Some(error) = &identity.error {
            ui.add_space(8.0);
            ui.horizontal_top(|ui| {
                ui.add_space(text_left);
                wrapped_text(
                    ui,
                    error,
                    theme::sans(tokens::FS_1, FontWeight::Regular),
                    tokens.color.err,
                );
            });
        }
        if !identity.actions.is_empty() {
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                ui.add_space(text_left);
                for &action in &identity.actions {
                    let button = Button::new(action.label());
                    let button = if action.is_primary() {
                        button.accent()
                    } else {
                        button
                    };
                    if button.show(ui).clicked() {
                        *requested = Some(action);
                    }
                }
            });
        }
    });
}

/// Wrapped copy, painted as text rather than laid out as a selectable label.
fn wrapped_text(ui: &mut Ui, text: &str, font: egui::FontId, color: Color32) {
    let galley = ui
        .painter()
        .layout(text.to_owned(), font, color, ui.available_width().max(1.0));
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, color);
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
}

/// The account's initials in a circle, or a person mark when no one is
/// signed in.
fn avatar(ui: &Ui, rect: Rect, initials: Option<&str>) {
    let tokens = Tokens::get(ui.ctx());
    let radius = rect.width() * 0.5;
    match initials {
        Some(initials) => {
            ui.painter().circle_filled(
                rect.center(),
                radius,
                tokens.color.accent.gamma_multiply(0.18),
            );
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                initials,
                theme::sans(tokens::FS_2, FontWeight::SemiBold),
                tokens.color.accent,
            );
        }
        None => {
            ui.painter()
                .circle_filled(rect.center(), radius, tokens.color.bg_elevated);
            ui.painter().circle_stroke(
                rect.center(),
                radius - 0.5,
                Stroke::new(1.0, tokens.color.border),
            );
            // A head over a pair of shoulders, drawn to the circle's scale.
            let stroke = Stroke::new(1.5, tokens.color.text_faint);
            let unit = radius / 20.0;
            let center = rect.center();
            ui.painter()
                .circle_stroke(center + vec2(0.0, -4.0 * unit), 4.5 * unit, stroke);
            let shoulders = (0..=16)
                .map(|step| {
                    let angle = std::f32::consts::PI * (1.0 + step as f32 / 16.0);
                    center + vec2(0.0, 11.0 * unit) + 8.5 * unit * vec2(angle.cos(), angle.sin())
                })
                .collect::<Vec<_>>();
            ui.painter().add(egui::Shape::line(shoulders, stroke));
        }
    }
}

/// Up to two initials; `None` for a name with no letter or digit in it, which
/// the avatar draws as the generic head rather than a dash.
fn initials(value: &str) -> Option<String> {
    let letters = value
        .split_whitespace()
        .filter_map(|part| part.chars().find(char::is_ascii_alphanumeric))
        .take(2)
        .collect::<String>()
        .to_uppercase();
    (!letters.is_empty()).then_some(letters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::cloud_account::PrincipalSummary;

    #[test]
    fn signed_out_offers_exactly_sign_in() {
        let identity = identity_model(&CloudSessionSnapshot::default());
        assert_eq!(identity.actions, vec![AccountAction::SignIn]);
        assert_eq!(identity.status, ("Local only", None));
    }

    /// A held session names its account and offers the same actions, in reach
    /// of the server or not.
    #[test]
    fn a_held_session_names_its_account_and_offers_refresh_and_sign_out() {
        for (phase, status) in [
            (CloudSessionPhase::Active, ("Signed in", None)),
            (
                CloudSessionPhase::Offline,
                ("Offline", Some(Problem::Warning)),
            ),
        ] {
            let identity = identity_model(&CloudSessionSnapshot {
                phase,
                principal: Some(PrincipalSummary {
                    email: Some("engineer@example.com".to_owned()),
                    display_name: Some("Example Engineer".to_owned()),
                }),
                ..CloudSessionSnapshot::default()
            });
            assert_eq!(identity.title, "Example Engineer");
            assert_eq!(identity.detail, "engineer@example.com");
            assert_eq!(identity.initials.as_deref(), Some("EE"));
            assert_eq!(identity.status, status);
            assert_eq!(
                identity.actions,
                vec![AccountAction::RefreshSession, AccountAction::SignOut]
            );
        }
    }

    #[test]
    fn initials_are_derived_without_fixture_fallbacks() {
        assert_eq!(initials("Ada Lovelace").as_deref(), Some("AL"));
        assert_eq!(initials("RSpice Labs LLC").as_deref(), Some("RL"));
        // No letters: the avatar draws its head, not a dash.
        assert_eq!(initials("\u{2014}"), None);
    }
}
