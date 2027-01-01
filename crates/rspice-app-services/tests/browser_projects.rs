//! Projects that the browser keeps itself, in a browser window with its real
//! storage.

#![cfg(target_arch = "wasm32")]

use std::cell::RefCell;
use std::rc::Rc;

use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    BrowserReopenResult, PersistenceBinding, browser_keeps_project, keep_new_browser_project,
    release_browser_handle, replace_browser_project, start_browser_binding_reopen,
};
use rspice_design::library::{Cell, Library, View, ViewType};
use rspice_project::{ProjectFile, ProjectLibraries, ProjectWorkspace, serialize_project_file};
use uuid::Uuid;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

/// Two versions of a project: its id, and each one's name and bytes.
fn versions() -> (String, Vec<u8>, Vec<u8>) {
    let workspace = ProjectWorkspace::default();
    let mut cell = Cell::new(workspace.project.top_cell.clone());
    let view = workspace.active_view.view.clone();
    cell.add_view(View::new(view, ViewType::Schematic));
    let mut library = Library::new(workspace.project.root_library.clone());
    library.add_cell(cell);
    let mut libraries = ProjectLibraries::default();
    libraries.add_library(library);
    let mut project = ProjectFile::new(workspace, libraries);
    let id = project.workspace.project.id().to_string();
    let mut version = |name: &str| {
        (project.workspace.project.rename(name.to_owned())).expect("the project takes the name");
        (serialize_project_file(&project).expect("the project is written")).into_bytes()
    };
    (id, version("First"), version("Second"))
}

/// Open the kept project `id`: what its file holds, and its binding.
async fn open(id: Uuid) -> (Vec<u8>, PersistenceBinding) {
    let answer = Rc::new(RefCell::new(None));
    let is_open = js_sys::Promise::new(&mut |resolve, _| {
        let answer = Rc::clone(&answer);
        start_browser_binding_reopen(id, move |result| {
            *answer.borrow_mut() = Some(result);
            let _ = resolve.call0(&JsValue::NULL);
        });
    });
    (JsFuture::from(is_open).await).expect("the browser answers");
    let answer = answer.borrow_mut().take();
    match answer.expect("the browser says something") {
        BrowserReopenResult::Opened {
            handle_id,
            binding,
            bytes,
        } => (
            bytes.into_parts().0,
            PersistenceBinding::Browser { handle_id, binding },
        ),
        BrowserReopenResult::Missing(why)
        | BrowserReopenResult::Denied(why)
        | BrowserReopenResult::Failed(why) => panic!("the project does not open: {why}"),
    }
}

fn close(binding: &PersistenceBinding) {
    let PersistenceBinding::Browser { handle_id, .. } = binding;
    release_browser_handle(*handle_id);
}

/// Another version takes the place of a kept project and the one before comes
/// back, each as a Save of its own. A tab whose project was changed by another
/// one in the meantime changes nothing.
#[wasm_bindgen_test]
async fn a_version_takes_the_place_of_a_kept_project_and_goes_back() {
    let (project, first, second) = versions();
    let id = (keep_new_browser_project("Kept.rspiceproj", project, first.clone()).await)
        .expect("the browser keeps the project");
    assert!(browser_keeps_project(id).await);
    let (bytes, binding) = open(id).await;
    assert_eq!(bytes, first);
    let (_, in_another_tab) = open(id).await;

    let replaced = (replace_browser_project(&binding, second.clone()).await)
        .expect("the other version takes its place");
    let opened = replaced.read().await.expect("the other version reads");
    assert_eq!(opened.file.workspace.project.name(), "Second");
    assert_eq!(open(id).await.0, second);
    let refused = replace_browser_project(&in_another_tab, first.clone()).await;
    assert!(refused.is_err(), "the other tab has an old version");
    assert_eq!(open(id).await.0, second);

    let back = replaced
        .put_back()
        .await
        .expect("the version before is back");
    assert_eq!(open(id).await.0, first);
    // Work goes on from there.
    let again = (replace_browser_project(&back, second.clone()).await)
        .expect("the project can be saved again");
    assert_eq!(open(id).await.0, second);
    close(&again.binding);
    close(&in_another_tab);

    forget(id).await;
    assert!(!browser_keeps_project(id).await);
}

/// Remove the file of the project `id`, so a run leaves the browser as it
/// found it.
async fn forget(id: Uuid) {
    let remove = js_sys::Function::new_with_args(
        "name",
        "return navigator.storage.getDirectory()
            .then(root => root.getDirectoryHandle('rspice-projects'))
            .then(projects => projects.removeEntry(name));",
    );
    let name = format!("{id}.rspiceproj").into();
    let removed = (remove.call1(&JsValue::NULL, &name)).expect("it is asked");
    (JsFuture::from(js_sys::Promise::from(removed)).await).expect("the file is removed");
}
