//! Browser drops arrive as a batch of handles. Read only what the receiving
//! workflow needs and keep each batch bound to its original destination.

use super::*;
use rspice_app_state::state::{MAX_PROJECT_CODE_SOURCE_BYTES, MAX_PROJECT_SOURCE_BUNDLE_BYTES};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Destination {
    project: rspice_project::lifecycle::BrowserOperationContext,
    workspace: Workspace,
    launcher: bool,
    model_sheet: bool,
}

impl Destination {
    fn capture(app: &RSpiceApp) -> Self {
        let state = &app.state;
        Self {
            project: state
                .platform
                .project_lifecycle
                .authority
                .browser_operation_context(
                    &state.model.workspace.content.project.id().to_string(),
                    state.platform.browser_project_binding_receipt.as_ref(),
                ),
            workspace: state.workbench.workspace,
            launcher: !state.platform.project_lifecycle.is_open()
                || state.project.project_launcher_open,
            model_sheet: state.models.model_files.takes_dropped_files(),
        }
    }

    /// The deck chooser has its own size checks and never uses dropped bytes.
    fn reads_sources(&self, app: &RSpiceApp, files: &[DroppedFile]) -> bool {
        let kinds: Vec<_> = files.iter().map(kind_of).collect();
        if self.model_sheet {
            return kinds.iter().all(|kind| kind.may_hold_models());
        }
        !self.launcher
            && (takes_model_files(app, files, &kinds) || kinds.contains(&Dropped::VerilogA))
    }
}

fn fits_source_budget(size: f64, read: usize) -> bool {
    (0.0..=MAX_PROJECT_CODE_SOURCE_BYTES as f64).contains(&size)
        && size + read as f64 <= MAX_PROJECT_SOURCE_BUNDLE_BYTES as f64
}

#[cfg(target_arch = "wasm32")]
async fn read_files(
    handles: Vec<egui::DroppedFileHandle>,
    mut files: Vec<DroppedFile>,
    sources: bool,
) -> Result<Vec<DroppedFile>, String> {
    use rspice_app_services::io::project_io::{BROWSER_FILE_BYTES, BROWSER_FILE_TOO_LARGE};
    use rspice_app_state::state::MAX_PROJECT_SOURCE_FILES;

    if sources && files.len() > MAX_PROJECT_SOURCE_FILES {
        return Err(format!(
            "A source bundle can contain at most {MAX_PROJECT_SOURCE_FILES} files."
        ));
    }

    let mut read = 0;
    for (handle, file) in handles.into_iter().zip(&mut files) {
        let check_size = |size: f64| {
            if sources && !fits_source_budget(size, read) {
                Err(format!(
                    "{} exceeds the source file or bundle size limit.",
                    file.name
                ))
            } else if !(0.0..=BROWSER_FILE_BYTES as f64).contains(&size) {
                Err(BROWSER_FILE_TOO_LARGE.to_owned())
            } else {
                Ok(())
            }
        };
        if let Some(web) = handle.web_file() {
            check_size(web.size())?;
        }
        if let Ok(bytes) = handle.bytes_async().await {
            check_size(bytes.len() as f64)?;
            read += bytes.len();
            file.bytes = Some(bytes.into());
        }
    }
    Ok(files)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn take_drop(ctx: &Context, app: &mut RSpiceApp) -> Vec<DroppedFile> {
    use std::collections::VecDeque;
    use std::sync::{Arc, OnceLock};

    // Retain drop order when reads finish out of order. A project switch
    // invalidates even unfinished reads, so they cannot delay a later drop.
    #[derive(Clone)]
    struct Batch {
        destination: Destination,
        result: Arc<OnceLock<Result<Vec<DroppedFile>, String>>>,
    }

    type Pending = VecDeque<Batch>;
    let id = egui::Id::new("rspice.browser.drops");
    let handles = ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
    if !handles.is_empty()
        && (!app.state.application_modal_open()
            || app.state.models.model_files.takes_dropped_files())
    {
        let destination = Destination::capture(app);
        let files: Vec<_> = handles
            .iter()
            .map(|handle| DroppedFile {
                path: None,
                name: handle.path().to_string_lossy().into_owned(),
                bytes: None,
            })
            .collect();
        let sources = destination.reads_sources(app, &files);
        let result = Arc::new(OnceLock::new());
        ctx.data_mut(|data| {
            data.get_temp_mut_or_default::<Pending>(id)
                .push_back(Batch {
                    destination,
                    result: result.clone(),
                })
        });
        if sources
            || matches!(files.as_slice(), [file] if matches!(kind_of(file), Dropped::Project | Dropped::Schematic))
        {
            let ctx = ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let _ = result.set(read_files(handles, files, sources).await);
                ctx.request_repaint();
            });
        } else {
            let _ = result.set(Ok(files));
        }
    }
    let ready = ctx.data_mut(|data| {
        let pending = data.get_temp_mut_or_default::<Pending>(id);
        if !pending.is_empty() {
            let current = Destination::capture(app);
            pending.retain(|batch| batch.destination == current);
        }
        let ready = pending.front()?.result.get()?.clone();
        pending.pop_front();
        Some((
            ready,
            pending
                .front()
                .is_some_and(|next| next.result.get().is_some()),
        ))
    });
    let Some((result, more)) = ready else {
        return Vec::new();
    };
    if more {
        ctx.request_repaint();
    }
    result.unwrap_or_else(|error| {
        app.state.report_failure("Nothing opened", error);
        Vec::new()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_browser_drops_do_not_follow_navigation_or_project_replacement() {
        let mut app = RSpiceApp::test_instance();
        app.state.workbench.activate(Workspace::Netlist);
        let target = Destination::capture(&app);
        let file = DroppedFile {
            path: None,
            name: "test.cir".to_owned(),
            bytes: None,
        };
        assert!(!target.reads_sources(&app, std::slice::from_ref(&file)));
        app.state.workbench.activate(Workspace::Models);
        let models = Destination::capture(&app);
        assert_ne!(models, target);
        assert!(models.reads_sources(&app, &[file]));
        app.state
            .platform
            .project_lifecycle
            .authority
            .reset_for_new_project();
        assert_ne!(Destination::capture(&app), models);
    }

    #[test]
    fn browser_source_limits_apply_before_and_after_reading() {
        let limit = MAX_PROJECT_CODE_SOURCE_BYTES as f64;
        assert!(fits_source_budget(limit, 0));
        assert!(!fits_source_budget(limit + 1.0, 0));
        assert!(!fits_source_budget(f64::NAN, 0));
        assert!(!fits_source_budget(1.0, MAX_PROJECT_SOURCE_BUNDLE_BYTES));
    }
}
