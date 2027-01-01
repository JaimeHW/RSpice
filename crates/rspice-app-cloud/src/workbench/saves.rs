//! Projects in the cloud: File > Save to cloud, Open from cloud and Versions in
//! the cloud, and what the title bar says of the project in front.
//!
//! The windows and the title bar draw [`Facts`] and nothing else, and hand
//! back what was asked for as an [`Ask`]. The work behind them carries it out,
//! and writes the facts again when something is new. [`to_cloud`] sends what
//! was saved on this computer; [`from_cloud`] reads, opens and changes what is
//! in the cloud.

mod facts;
mod from_cloud;
mod to_cloud;
mod window;

use egui::Context;

pub use facts::{
    Account, Ask, Asked, AskedFor, CloudProject, Download, DownloadTrouble, EachSave, Facts, Here,
    InCloud, Known, LocalVersion, NotSent, Question, Sending, Sizes, Versions,
};
pub use from_cloud::{Coming, Taken};
pub(crate) use from_cloud::{go_over, went_over};
pub use window::OpenWindows;

use crate::services::saves::record::Records;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;

/// Projects in the cloud, held by the application beside its state.
#[derive(Default)]
pub struct Saves {
    pub facts: Facts,
    /// What this computer knows of its projects that are in the cloud.
    pub(crate) records: Records,
    /// What was asked for in a window, until the work takes it.
    asks: Vec<Ask>,
    /// What is typed and selected in the windows.
    windows: window::Windows,
    to_cloud: to_cloud::ToCloud,
    from_cloud: from_cloud::FromCloud,
}

impl Saves {
    /// The files with results that a project of this computer names and only
    /// another computer has. A project that misses nothing else says nothing
    /// of it.
    pub fn results_elsewhere(&self) -> std::collections::HashSet<String> {
        self.records.results_elsewhere()
    }

    /// Have the work carry `ask` out, with the next frame.
    pub fn ask(&mut self, ask: Ask) {
        self.asks.push(ask);
    }
}

/// Carry out what was asked for, and take what the threads beside the window
/// finished. Runs every frame.
pub(crate) fn poll(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    for ask in std::mem::take(&mut cx.own.saves.asks) {
        match ask {
            Ask::SaveToCloud { .. }
            | Ask::EachSave(_)
            | Ask::SendAgain(_)
            | Ask::OpenMine
            | Ask::KeepMine
            | Ask::TakeFromCloud
            | Ask::KeepOnlyHere
            | Ask::SaveToCloudAgain => to_cloud::carry_out(cx, ctx, ask),
            Ask::ReadProjects
            | Ask::ReadVersions(_)
            | Ask::Open { .. }
            | Ask::GoOn { .. }
            | Ask::StopDownload
            | Ask::Rename { .. }
            | Ask::DeleteProject { .. }
            | Ask::DeleteVersion { .. }
            | Ask::GoBack { .. }
            | Ask::OpenAsCopy { .. } => from_cloud::carry_out(cx, ctx, ask),
            Ask::Forget => cx.own.saves.facts.asked = None,
        }
    }
    to_cloud::poll(cx, ctx);
    from_cloud::poll(cx, ctx);
}
