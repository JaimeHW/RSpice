//! The live session in the title bar: that there is one, who is there and
//! what they look at, and the way to its window and out of it.

use std::collections::HashSet;

use egui::{Align, Layout, Ui};

use crate::services::live_sessions::{Facts, Phase, Side};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Button, MenuRow, menu_popup};
use crate::workbench::live_session::Live;
use rspice_app_workbench::workbench::chrome::title_bar::MENU_POPUP_GAP;

/// What was chosen in the title bar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::workbench) enum PresenceAction {
    OpenWindow,
    Finish,
}

/// What the button in the title bar says.
fn says(live: &Live) -> Option<String> {
    let session = live.session()?;
    let others: HashSet<_> = (live.seen().iter()).map(|app| app.seat.account).collect();
    let state = session.state();
    let facts = state.facts.as_ref();
    let here = facts.map_or(0, |facts| {
        (facts.people.iter())
            .filter(|person| person.me || others.contains(&person.account))
            .count()
    });
    let waiting = facts.map_or(0, |facts| {
        facts.people.iter().filter(|person| person.waits).count()
    });
    let joined = facts.is_some_and(|facts| facts.people.len() - waiting > 1);
    let asks = match &state.side {
        Some(Side::Host(host)) => waiting + host.run_asks().len(),
        _ => 0,
    };
    let host_gone = matches!(&state.side, Some(Side::Guest(guest)) if !guest.host_connected());
    Some(match &state.phase {
        Phase::Opening => "Live: connecting".to_owned(),
        Phase::WaitsForHost => "Live: waiting for the host".to_owned(),
        Phase::Over(_) => return None,
        Phase::Open if !state.side.as_ref().is_some_and(Side::connected) => {
            "Live: connecting again".to_owned()
        }
        Phase::Open if host_gone => "Live: the host is not connected".to_owned(),
        Phase::Open if asks == 1 => "Live: 1 person waits for you".to_owned(),
        Phase::Open if asks > 1 => format!("Live: {asks} people wait for you"),
        Phase::Open if here > 1 => format!("Live: {here} people"),
        Phase::Open if joined => "Live: nobody else is here".to_owned(),
        Phase::Open => "Live: nobody has joined yet".to_owned(),
    })
}

/// Draw the session's button while there is a session, and the menu under it.
pub(in crate::workbench) fn session_presence(
    ui: &mut Ui,
    live: &Live,
    large_target: bool,
) -> Option<PresenceAction> {
    let says = says(live)?;
    let mut button = Button::new(&says).ghost().menu();
    if large_target {
        button = button.min_height(44.0);
    }
    let button = button.show(ui);
    let mut chosen = None;
    menu_popup(&button).gap(MENU_POPUP_GAP).show(|ui| {
        ui.set_min_width(260.0);
        people(ui, live);
        if MenuRow::command("Live session\u{2026}").show(ui).clicked() {
            chosen = Some(PresenceAction::OpenWindow);
            ui.close();
        }
        let hosting = live
            .session()
            .is_some_and(|session| session.state().hosting);
        let finish = if hosting {
            "End session"
        } else {
            "Leave session"
        };
        if MenuRow::command(finish).show(ui).clicked() {
            chosen = Some(PresenceAction::Finish);
            ui.close();
        }
    });
    chosen
}

/// Who is in the session, each with the sheet they look at.
fn people(ui: &mut Ui, live: &Live) {
    let seen = live.seen();
    let Some(facts) = live
        .session()
        .and_then(|session| session.state().facts.clone())
    else {
        return;
    };
    let Facts { people, .. } = facts;
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    for person in people.iter().filter(|person| !person.waits) {
        let apps: Vec<_> = (seen.iter())
            .filter(|app| app.seat.account == person.account)
            .collect();
        let shows = apps.iter().find_map(|app| app.shows.clone());
        let where_ = match shows {
            _ if person.me => "You".to_owned(),
            Some(sheet) => sheet,
            None if apps.is_empty() => "Not connected".to_owned(),
            None => String::new(),
        };
        ui.horizontal(|ui| {
            ui.add_space(tokens::SP_3);
            ui.label(
                egui::RichText::new(&person.name)
                    .font(font.clone())
                    .color(t.color.text),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(tokens::SP_3);
                let text = egui::RichText::new(where_)
                    .font(font.clone())
                    .color(t.color.text_dim);
                ui.add(egui::Label::new(text).truncate());
            });
        });
    }
    ui.separator();
}
