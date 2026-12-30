//! A live session and published pages at the same time.

use rspice_app_cloud::services::shared_page::SharedProject;
use rspice_app_cloud::workbench::cloud::commands::CloudCommand;
use rspice_app_services::workbench::lifecycle::project_lifecycle;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationResponse;
use rspice_app_workbench::workbench::framework::feature::CommandSet as _;
use rspice_app_workbench::workbench::framework::requests::OpenSharedProject;

use super::*;
use crate::feature_tests::replay::Replay;
use crate::workbench::features;

/// Open the Publish window in the window of `app`.
fn publish(app: &mut RSpiceApp) -> Replay {
    CloudCommand::Publish.execute(&mut features::cx(app));
    Replay::of(std::mem::replace(app, RSpiceApp::test_instance()))
}

/// Everything that `window` says.
fn says(window: &mut Replay) -> String {
    (window.frames(Vec::new()).iter())
        .map(|control| format!("{} {}\n", control.label, control.value))
        .collect()
}

#[test]
fn only_the_host_publishes_the_shared_project() {
    let mut room = Room::open(EDIT);
    let refusal = "This is Ada\u{2019}s project, and only Ada can publish it.";
    let said = says(&mut publish(&mut room.max));
    assert!(said.contains(refusal), "{said}");
    let mut window = publish(&mut room.ada);
    let began = Instant::now();
    loop {
        let said = says(&mut window);
        assert!(!said.contains(refusal), "{said}");
        if said.contains("Title Filter") {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(20), "{said}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Have `app` open the project of a page, which has arrived.
fn open_page(app: &mut RSpiceApp) {
    let mut author = RSpiceApp::test_instance();
    new_project(&mut author, "From a page");
    app.cloud.publishing.web.hold(SharedProject {
        project: project_lifecycle::snapshot(&author.state).unwrap(),
        url: "https://share.rspice.app/23456789abcd/v1".to_owned(),
    });
    app.state.workbench.outbox.push(OpenSharedProject);
    app.after_contribution();
}

fn name(app: &RSpiceApp) -> &str {
    app.state.model.workspace.content.project.name()
}

#[test]
fn the_project_of_a_page_takes_the_place_of_the_shared_one_and_ends_the_session() {
    let mut room = Room::open(LOOK);
    room.settle();
    open_page(&mut room.ada);
    assert!(room.ada.state.shell.leaves_live_session.is_some());
    room.ada.answer_leave_live_session(false);
    room.settle();
    assert_eq!(name(&room.ada), "Filter");
    assert!(room.ada.state.model.live.hosting, "the session goes on");
    assert!(room.ada.cloud.publishing.web.take().is_none());

    open_page(&mut room.ada);
    room.ada.answer_leave_live_session(true);
    // It is not saved, and nothing of it is to be kept.
    (room.ada).handle_confirmation_response(ConfirmationResponse::No);
    room.settle();
    assert_eq!(name(&room.ada), "From a page");
    assert!(!room.ada.state.model.live.hosting);
    assert_eq!(name(&room.max), "Filter");

    // A guest has nothing to lose, so nobody asks.
    let mut room = Room::open(LOOK);
    open_page(&mut room.max);
    assert_eq!(name(&room.max), "From a page");
    draw(&mut room.ada, ComponentType::Capacitor, 8);
    room.settle();
    assert_eq!(name(&room.max), "From a page");
    assert!(!room.max.state.model.safe_mode.hosts_project());
    assert!(!room.max.state.model.schematic.session.read_only);
    assert!(room.ada.state.model.live.hosting);
}
