//! What the windows about projects in the cloud show, and what can be asked
//! for in them.

use rspice_cloud_client::contract::{NewerSave, Project, ProjectVersion, StorageUse};
use rspice_cloud_live::Uuid;

pub use crate::services::saves::{EachSave, OtherFiles};

/// What the windows and the title bar show at the moment.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub account: Account,
    /// The server could not be reached when it was asked last.
    pub no_connection: bool,
    /// The name of this computer, as a version names it that is saved here.
    pub computer: String,
    /// What the account's files take in the cloud, once the server has said it.
    pub storage: Option<StorageUse>,
    /// The project in front. `None` when none is open.
    pub here: Option<Here>,
    /// The account's projects, once [`Ask::ReadProjects`] asked for them.
    pub projects: Known<Vec<CloudProject>>,
    /// The versions of one project, once [`Ask::ReadVersions`] asked for them.
    pub versions: Known<Versions>,
    /// A version on its way to this computer, or why it did not arrive. It is
    /// there from the moment that [`Ask::Open`], [`Ask::OpenAsCopy`],
    /// [`Ask::GoBack`] or [`Ask::TakeFromCloud`] is carried out and something
    /// has to be downloaded, and gone when the project is open or the download
    /// was given up. The window that asked for it closes then.
    pub download: Option<Download>,
    /// The change that a window asked for last, until it is done.
    pub asked: Option<Asked>,
    /// What RSpice has to ask about the project in front.
    pub question: Option<Question>,
}

/// Whether the person can save in the cloud.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Account {
    /// The server has not said it yet.
    #[default]
    NotKnown,
    SignedOut,
    /// Saving is not in the plan. Opening, renaming and deleting still work.
    NoPlan,
    Ready,
}

/// An answer of the server.
#[derive(Debug, Clone, Default)]
pub enum Known<T> {
    #[default]
    NotAsked,
    Asking,
    Is(T),
    /// It could not be read, and why, as a sentence.
    Failed(String),
}

/// The project in front.
#[derive(Debug, Clone, Default)]
pub struct Here {
    pub name: String,
    /// Why it cannot be saved in the cloud, as a sentence: it is the project
    /// of a live session's host, or its file cannot be written.
    pub refused: Option<String>,
    /// How large it is, once its files were read.
    pub sizes: Option<Sizes>,
    /// What it reads from other folders. `None` when there is nothing, or its
    /// files were not read yet.
    pub elsewhere: Option<Elsewhere>,
    /// `None` when it is not in the cloud of this person.
    pub cloud: Option<InCloud>,
}

/// What a project reads from other folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elsewhere {
    /// The names of the files, and of the libraries in folders of their own.
    pub names: Vec<String>,
    /// How large the project is with copies of them.
    pub sizes: Sizes,
}

/// The size of a project in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    pub with_results: u64,
    pub without_results: u64,
    /// How much of each the cloud has no room for, in bytes. 0 when it fits.
    pub too_much_with_results: u64,
    pub too_much_without_results: u64,
}

/// The bytes that are free in `storage`.
pub(super) fn free_in(storage: StorageUse) -> u64 {
    storage.limit_bytes.saturating_sub(storage.used_bytes)
}

/// "nmos.lib", "nmos.lib and step.csv", or "nmos.lib, step.csv and 3 more".
pub(super) fn few(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, two, more @ ..] => format!("{one}, {two} and {} more", more.len()),
    }
}

/// A project of this computer that is in the cloud.
#[derive(Debug, Clone, PartialEq)]
pub struct InCloud {
    pub id: Uuid,
    /// Its name in the cloud, which can be another one than here.
    pub name: String,
    pub each_save: EachSave,
    pub sending: Sending,
    /// The names of the files in other folders that the last Save went to the
    /// cloud without, unless the person wanted that.
    pub without: Vec<String>,
}

/// What became of the last Save.
#[derive(Debug, Clone, PartialEq)]
pub enum Sending {
    /// The server was not asked yet, or the Save stays on this computer. The
    /// title bar says nothing.
    Quiet,
    /// It is the newest version in the cloud, saved at this time (RFC 3339).
    Done { saved_at: String },
    /// Bytes sent, and bytes that have to be sent. Nothing is known of them
    /// while RSpice finds out what is new.
    UnderWay {
        bytes: Option<(u64, u64)>,
        since: crate::time_compat::Instant,
        /// The size of the whole version.
        size: u64,
        saved_at: String,
    },
    /// It goes when the connection is back.
    Waits { saved_at: String, size: u64 },
    NotSent {
        why: NotSent,
        saved_at: String,
        size: u64,
    },
}

/// Why a Save did not go to the cloud.
#[derive(Debug, Clone, PartialEq)]
pub enum NotSent {
    /// Another computer saved a version in the meantime.
    SavedElsewhere(NewerSave),
    /// The version needs more room than is free, in bytes.
    StorageFull {
        needs: u64,
        free: u64,
    },
    NoPlan,
    SignedOut,
    /// The project was deleted from the cloud.
    Deleted,
    /// Anything else, as a sentence. The next Save tries again.
    Failed(String),
}

/// A project of the list in Open from cloud.
#[derive(Debug, Clone)]
pub struct CloudProject {
    pub project: Project,
    /// Its file on this computer, when it has one.
    pub file: Option<String>,
}

/// The versions of one project, newest first.
#[derive(Debug, Clone)]
pub struct Versions {
    pub project: Project,
    pub versions: Vec<ProjectVersion>,
}

/// A version on its way to this computer.
#[derive(Debug, Clone, PartialEq)]
pub struct Download {
    /// The name of the project in the cloud.
    pub name: String,
    pub done: u64,
    /// 0 until it is known what has to be downloaded.
    pub of: u64,
    /// Why it stopped. [`Ask::GoOn`] goes on where it was.
    pub trouble: Option<DownloadTrouble>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadTrouble {
    NoConnection,
    DiskFull {
        free: u64,
    },
    /// Anything else, as a sentence.
    Failed(String),
}

/// A change in the cloud that a window waits for.
#[derive(Debug, Clone, PartialEq)]
pub struct Asked {
    pub what: AskedFor,
    /// Why it did not happen, as a sentence. The window stays open then.
    pub failed: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskedFor {
    Rename {
        project: Uuid,
    },
    DeleteProject {
        project: Uuid,
    },
    DeleteVersion {
        project: Uuid,
        number: u32,
    },
    GoBack {
        project: Uuid,
        number: u32,
    },
    /// One of the two versions in a [`Question`] was taken.
    Choice,
    /// What the project reads from other folders is copied into its own.
    Copies,
}

/// What RSpice asks about the project in front by itself.
#[derive(Debug, Clone, PartialEq)]
pub enum Question {
    /// The project was opened, and another computer saved it since.
    Newer {
        cloud: ProjectVersion,
        here: LocalVersion,
        /// What has to be downloaded, once it is known.
        download_bytes: Option<u64>,
    },
    /// Another computer saved it, and it changed here too.
    SavedElsewhere {
        cloud: ProjectVersion,
        here: LocalVersion,
    },
    /// The project was deleted from the cloud.
    Deleted,
}

/// The version of a project in its file on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVersion {
    /// The name of this computer.
    pub computer: String,
    pub saved_at: String,
    pub size_bytes: u64,
}

/// What a person asks for in one of the windows.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// Put the project in front in the cloud under `name`, and send every Save
    /// from now on. With copies, [`Facts::asked`] says how that goes, and
    /// nothing goes to the cloud when one cannot be made.
    SaveToCloud {
        name: String,
        each_save: EachSave,
        /// `None` when it reads nothing from other folders.
        other_files: Option<OtherFiles>,
    },
    /// What becomes of the files in other folders, from now on.
    OtherFiles(OtherFiles),
    /// Send every Save of the project in front this way from now on.
    EachSave(EachSave),
    /// Send the last Save once more, this way.
    SendAgain(EachSave),
    /// Read [`Facts::projects`] and [`Facts::storage`].
    ReadProjects,
    /// Read [`Facts::versions`] and [`Facts::storage`].
    ReadVersions(Uuid),
    /// Open a project from its file on this computer when it has one, and
    /// otherwise download it into `folder`. A browser has no folder.
    Open {
        project: Uuid,
        folder: Option<std::path::PathBuf>,
    },
    /// Go on with the download that stopped, into another folder if there is
    /// one.
    GoOn {
        folder: Option<std::path::PathBuf>,
    },
    /// Give the download up, and take away what arrived.
    StopDownload,
    Rename {
        project: Uuid,
        name: String,
    },
    DeleteProject {
        project: Uuid,
    },
    DeleteVersion {
        project: Uuid,
        number: u32,
    },
    /// Make `number` the newest version, here and in the cloud.
    GoBack {
        project: Uuid,
        number: u32,
    },
    /// Open `number` as a new project that is not in the cloud.
    OpenAsCopy {
        project: Uuid,
        number: u32,
    },
    /// The answers to a [`Question`]: leave the file as it is and go on in it;
    /// save the version of this computer over the other one, which stays in
    /// the list; take the version of the cloud, while the one of this computer
    /// goes to the list.
    OpenMine,
    KeepMine,
    TakeFromCloud,
    /// The project was deleted from the cloud: keep it here alone, or put it
    /// back.
    KeepOnlyHere,
    SaveToCloudAgain,
    /// Forget what [`Facts::asked`] says of the last change. A project that
    /// waits for its copies does not go to the cloud then.
    Forget,
}
