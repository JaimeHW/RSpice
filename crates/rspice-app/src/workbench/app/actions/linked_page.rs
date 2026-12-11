//! Showing the page a link names, inside the workspace the link opened.
//!
//! Only the browser follows links today; the function lives outside the
//! browser's own module so the native tests read what a link opens.

use crate::workbench::app_state::AppState;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::requests::OpenStimulusDefinition;
use rspice_app_workbench::workbench::localization::MessageId;
use rspice_app_workbench::workbench::routing::surface_catalog::LinkedPage;

/// Show the page a link names, when the link opened its workspace: a page
/// of Verify or Simulate, or a stimulus of the Stimulus Library by its id,
/// which opens as Open in Stimulus Library opens it. A stimulus the project
/// does not hold leaves the library as it was, and the status line says so.
pub(in crate::workbench) fn show(state: &mut AppState, page: LinkedPage) {
    match page {
        LinkedPage::Verify(page) if state.workbench.workspace == Workspace::Verify => {
            state.simulate.verification_page = page;
        }
        LinkedPage::Simulate(page) if state.workbench.workspace == Workspace::Simulate => {
            state.simulate.simulation_page = page;
        }
        LinkedPage::Stimulus(id) if state.workbench.workspace == Workspace::Stimulus => {
            let library = &state.model.workspace.content.stimulus_library;
            match library.get(id).map(|stimulus| stimulus.name().to_owned()) {
                Some(name) => state.workbench.outbox.push(OpenStimulusDefinition(name)),
                // The link is read once, as the page opens, with nothing on
                // screen to grey.
                None => {
                    let refusal = state
                        .workbench
                        .messages()
                        .text(MessageId::StimulusLinkNamesNone);
                    state.model.report_warning("Link not opened", refusal);
                }
            }
        }
        LinkedPage::Verify(_) | LinkedPage::Simulate(_) | LinkedPage::Stimulus(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::RSpiceApp;
    use rspice_app_state::state::ComponentType;
    use rspice_app_state::state::stimulus_library::definition::{StimulusDefinition, StimulusId};

    /// A link to a stimulus opens the library on it, by its id whatever it
    /// is called now; a link to a stimulus the project lacks says so.
    #[test]
    fn a_link_to_a_stimulus_opens_it_in_the_library() {
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let stimulus = StimulusDefinition::new("sensor_drive", ComponentType::VoltageSourceSin)
            .expect("a stimulus");
        let id = stimulus.id();
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .insert(stimulus)
            .expect("an empty library takes it");
        app.state.workbench.activate(Workspace::Stimulus);

        show(&mut app.state, LinkedPage::Stimulus(id));
        app.after_contribution();
        assert_eq!(
            app.state.design.selected_stimulus_definition.as_deref(),
            Some("sensor_drive")
        );

        app.state.design.selected_stimulus_definition = None;
        show(&mut app.state, LinkedPage::Stimulus(StimulusId::new()));
        app.after_contribution();
        assert_eq!(app.state.design.selected_stimulus_definition, None);
        assert_eq!(
            app.state.raised_notices(),
            vec![(
                "Link not opened".to_owned(),
                "This link names a stimulus the project does not have.".to_owned()
            )]
        );
    }
}
