//! The hardcopy feature: Print, Export active view and Copy as image.
//!
//! Its commands are answered and carried out in a [`Cx`] over the feature's
//! own slot, the model, the session and the platform services' state, and
//! read what the results workspace shows through its port. Print and Export
//! active view open their workflow in the same context, which writes through
//! the export IO the context lends.
//!
//! The hardcopy dialog is the feature's dialog step, drawn in the same
//! context. The shell opens its workflow, in the same context, for the
//! requests other parts raise: a result document's figure export, and the
//! print another feature offers as its dialog's next step.

pub mod commands;

use crate::workbench::app::{
    HardcopyParts, HardcopyWorkflow, open_hardcopy_workflow, render_hardcopy_dialog,
};
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec};
use crate::workbench::framework::dialogs::DialogKey;
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureRegistry, Reads,
};
use crate::workbench::framework::requests::ClipboardImage;
use crate::workbench::hardcopy_adapters::sources::active_app_hardcopy_source_available;
use crate::workbench::slots::HardcopyState;
use crate::workbench::state::WorkbenchSession;

use commands::HardcopyCommand;

/// The hardcopy feature.
pub struct HardcopyFeature;

impl Feature for HardcopyFeature {
    type State = HardcopyState;
    type Session = WorkbenchSession;
    type Handles = crate::workbench::framework::feature::NoHandles;

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<HardcopyCommand>();
        registry.dialogs(DIALOGS);
    }
}

/// The dialog step the feature draws, under the key the shell's dialog order
/// lists it by: Page Setup, Print and Export. It runs every frame, open or
/// not: closed, it lets go of the work the dialog started.
const DIALOGS: &[FeatureDialog<HardcopyFeature>] = &[FeatureDialog {
    key: DialogKey("hardcopy.hardcopy"),
    is_open: |hardcopy| hardcopy.hardcopy.open,
    render: |cx, ctx| render_hardcopy_dialog(&mut workflow_parts(cx), ctx),
}];

/// What the hardcopy workflow reads and writes, borrowed from the feature's
/// context.
fn workflow_parts<'a>(cx: &'a mut Cx<'_, HardcopyFeature>) -> HardcopyParts<'a> {
    let hardcopy = &mut *cx.state;
    HardcopyParts {
        dialog: &mut hardcopy.hardcopy,
        model: cx.model,
        workbench: cx.wb,
        results: cx.peers.results(),
        parameter_labels: cx.peers.design().parameter_labels(),
        export_io: cx.handles.export_io,
    }
}

/// Open `workflow` on the active view, in the feature's context: for Print
/// and Export active view, and, as the shell asks, for a request another part
/// raised, the export workflow for a result document's figure or the print
/// workflow another feature offers as its dialog's next step.
pub fn open_workflow(cx: &mut Cx<'_, HardcopyFeature>, workflow: HardcopyWorkflow) {
    open_hardcopy_workflow(&mut workflow_parts(cx), workflow);
}

/// Copy as image: draw the selection, or the view, and hand the picture to
/// the platform clipboard, the status bar saying what was copied or why it
/// could not be.
fn copy_as_image(cx: &mut Cx<'_, HardcopyFeature>) {
    let copied =
        crate::workbench::app::dialogs::hardcopy::clipboard::copy_as_image(&workflow_parts(cx));
    match copied {
        Ok(copied) => {
            cx.wb.prompt(copied.summary());
            cx.wb.outbox.push(ClipboardImage(copied.image));
        }
        // What is known before the press, an empty view or a clipboard that
        // takes no picture, greys the command; a drawing that fails after it
        // is raised where the reader is looking.
        Err(error) => cx.model.report_failure(
            "Image not copied",
            format!(
                "Copy as image is unavailable: {}.",
                error.trim_end_matches('.')
            ),
        ),
    }
}

/// Whether the platform clipboard takes a picture. A browser hands its
/// clipboard only to a page served over HTTPS (or from this machine).
#[cfg(target_arch = "wasm32")]
fn clipboard_takes_pictures() -> bool {
    web_sys::window().is_some_and(|window| window.is_secure_context())
}

#[cfg(not(target_arch = "wasm32"))]
const fn clipboard_takes_pictures() -> bool {
    true
}

impl CommandSet for HardcopyCommand {
    type Feature = HardcopyFeature;
    const REGISTERED: &'static [Self] = &Self::LISTED;

    fn spec(self) -> CommandSpec {
        self.declared_spec()
    }

    /// The exports run whenever a project is open, which the shell's guard
    /// has already asked. Print, Export active view and Copy as image need a
    /// view to resolve, Print a host that prints and Copy as image a
    /// clipboard that takes a picture.
    fn availability(self, reads: &Reads<'_, HardcopyFeature>) -> CommandAvailability {
        let empty_view =
            || !active_app_hardcopy_source_available(reads.model, reads.wb, reads.results);
        let reason = match self {
            Self::CopyAsImage if !clipboard_takes_pictures() => {
                Some("the browser shares its clipboard only with a page served over HTTPS")
            }
            Self::CopyAsImage => empty_view().then_some("the view has nothing to draw"),
            Self::PrintHardcopy
                if !cfg!(any(
                    target_os = "windows",
                    target_os = "macos",
                    target_os = "linux",
                    target_arch = "wasm32"
                )) =>
            {
                Some("this platform cannot print")
            }
            Self::PrintHardcopy => empty_view().then_some("the view has nothing to print"),
            Self::ExportActiveView => empty_view().then_some("the view has nothing to export"),
        };
        reason.map_or(
            CommandAvailability::Available,
            CommandAvailability::Disabled,
        )
    }

    fn execute(self, cx: &mut Cx<'_, HardcopyFeature>) {
        match self {
            Self::PrintHardcopy => open_workflow(cx, HardcopyWorkflow::Print),
            Self::ExportActiveView => open_workflow(cx, HardcopyWorkflow::Export),
            Self::CopyAsImage => copy_as_image(cx),
        }
    }
}
