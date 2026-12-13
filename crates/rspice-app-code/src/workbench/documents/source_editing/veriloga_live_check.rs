//! The check a Verilog-A source gets while it is being written.
//!
//! Once the writer leaves the source alone for half a second it is read
//! through semantic analysis, off the editor's thread and short of
//! generating code, and what that finds is kept with the module as its
//! findings, listed in Problems and the inspector, until the text changes
//! again or is compiled. The same pause reads the source for the editor
//! ([`super::veriloga_reading`]), compiled or not. The browser build checks
//! in a worker kept for checks.

use crate::product::ProjectId;

use super::SelectedVerilogASource;
use super::page::VerilogAWorkbenchState;

/// How long the source has to stay as it is before it is checked.
pub(crate) const LIVE_CHECK_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);

/// Drive the check of `selected`, the source the editor shows, on by one
/// frame: take a finished check's findings into its module's record and its
/// reading into the editor's, note a change, and start a check once the
/// source has stood for [`LIVE_CHECK_PAUSE`]. Findings are not asked for
/// while the module compiles or waits to, or once a compile or a check has
/// spoken for its text as it stands; a reading is not asked for once one is
/// of the text as it stands. Nothing here reads the text: the source is
/// known by its revision and the digest the compiles keep of it.
pub(crate) fn drive_veriloga_live_check(
    ctx: &egui::Context,
    state: &mut VerilogAWorkbenchState,
    project_id: ProjectId,
    selected: &SelectedVerilogASource,
) {
    use std::sync::{Arc, Mutex, mpsc};

    use super::page::RunningVerilogACheck;
    use super::veriloga_reading::VerilogAReading;
    use crate::state::code_diagnostics::SourceDiagnosticCollection;
    use rspice_simulation::project_veriloga::live_check;

    if let Some(running) = state.live_check.running.take() {
        let received = running
            .receiver
            .lock()
            .map_or(Err(mpsc::TryRecvError::Disconnected), |receiver| {
                receiver.try_recv()
            });
        let answered = match received {
            Ok(answer) => Some((answer.findings, answer.reading)),
            Err(mpsc::TryRecvError::Empty) => None,
            // A check that ended without an answer says so, and is not
            // started again on the same text.
            Err(mpsc::TryRecvError::Disconnected) => Some((
                running.findings.then(live_check::stopped_check_findings),
                None,
            )),
        };
        if let Some((findings, reading)) = answered {
            // Kept with the text it was of, which may have moved on.
            if let Some(findings) = findings {
                let findings = SourceDiagnosticCollection::try_new(findings).unwrap_or_default();
                state.compiles.keep_check(
                    &running.key,
                    running.token.closure_digest,
                    Arc::new(findings),
                );
            }
            match reading {
                Some(reading) => {
                    state.reading = Some(Arc::new(VerilogAReading::new(
                        running.bundle.clone(),
                        reading,
                    )));
                }
                None => state.live_check.unread = Some(running.token),
            }
        } else {
            state.live_check.running = Some(running);
        }
    }
    let token = selected.token_in(project_id, &state.compiles);
    // A check of a source that has moved on is stopped: what it finds is of
    // another text, and a constant function it is stuck in must not hold
    // the next check up.
    if let Some(running) = state
        .live_check
        .running
        .take_if(|running| running.token != token)
    {
        running.cancellation.cancel();
    }
    let key = super::VerilogAModuleKey::of(selected);
    let findings = !state.compiles.compiling(&key)
        && super::veriloga_current_diagnostics(state, selected).is_none();
    let read = state.live_check.unread != Some(token)
        && !state
            .reading
            .as_ref()
            .is_some_and(|reading| reading.reads(selected.bundle()));
    if !findings && !read {
        state.live_check.edited = None;
        return;
    }
    let now = ctx.input(|input| input.time);
    let live = &mut state.live_check;
    let since = match live.edited {
        Some((edited, since)) if edited == token => since,
        _ => {
            live.edited = Some((token, now));
            now
        }
    };
    let pause = LIVE_CHECK_PAUSE.as_secs_f64();
    if now - since < pause {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(pause - (now - since)));
        return;
    }
    // One check at a time: a check of this text answers first, and its
    // answer wakes the next frame.
    if live.running.is_some() {
        return;
    }
    let (sender, receiver) = mpsc::channel();
    let wake = ctx.clone();
    let cancellation = live_check::CheckCancellation::default();
    let bundle = Arc::new(selected.bundle().clone());
    live_check::start_check(
        (*bundle).clone(),
        selected.selected_module().map(str::to_owned),
        findings,
        cancellation.clone(),
        sender,
        move || wake.request_repaint(),
    );
    live.running = Some(RunningVerilogACheck {
        key,
        token,
        findings,
        bundle,
        receiver: Arc::new(Mutex::new(receiver)),
        cancellation,
    });
}
