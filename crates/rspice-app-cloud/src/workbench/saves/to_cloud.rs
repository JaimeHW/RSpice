//! What was saved on this computer, on its way to the cloud.
//!
//! A Save that somebody asked for goes out when the project is in their cloud,
//! and goes on when the project is closed meanwhile. The project in front is
//! compared with the cloud once, when it is opened. What is known of it is
//! kept in its record, so nothing has to be remembered here when RSpice
//! closes.

mod choices;
mod copying;
mod first;
mod sizes;

use std::path::PathBuf;

use egui::Context;
use rspice_cloud_client::contract::{NewerSave, ProjectVersion};
use rspice_cloud_live::Uuid;
use rspice_project::cloud::CloudBinding;

use super::facts::free_in;
use super::{
    Account, Ask, AskedFor, Here, InCloud, LocalVersion, NotSent, OtherFiles, Question, Saves,
};
use crate::product::ContentDigest;
use crate::services::cloud_account::CloudSessionPhase;
use crate::services::saves::checking::{Checking, How, Local, Opened, Unknown};
use crate::services::saves::files::{Source, rfc3339};
use crate::services::saves::record::{Record, Records};
use crate::services::saves::sending::{Order, Sending, Stage, Why};
use crate::services::saves::{EachSave, computer};
use crate::time_compat::Instant;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::lifecycle::project_lifecycle::{LifecycleView, PersistenceBinding, file_of};

/// The feature of a plan that lets somebody save in the cloud.
const CLOUD_SAVES_FEATURE: &str = "cloud_saves";

/// What the sending keeps between frames.
#[derive(Default)]
pub(super) struct ToCloud {
    front: Option<Front>,
    /// The Saves on their way, also those of projects that were closed.
    ways: Vec<Way>,
    /// The project in front on its way to the cloud for the first time, until
    /// its file is saved.
    first: Option<first::First>,
    /// The Save of the project in front that waits for copies of what the
    /// project reads from other folders.
    copying: Option<copying::Copying>,
    sizes: sizes::Look,
    /// Whether something waited for the connection in the last frame.
    waited: bool,
    /// The bytes that were free in the cloud in the last frame.
    free: Option<u64>,
    /// Whether RSpice quits once everything is sent.
    quits: bool,
}

/// A Save on its way.
struct Way {
    sending: Sending,
    since: Instant,
    /// Since when it waits for the connection.
    waits: Option<Instant>,
}

/// The project in front, which is in the cloud.
struct Front {
    file: PathBuf,
    cloud: CloudBinding,
    who: Who,
    /// As it was read last, and how many changes the records had then.
    record: Record,
    changes: u64,
    /// What became of the last Save, while none is on its way.
    last: super::Sending,
    /// The question to the cloud whether another computer saved it.
    check: Option<Checking>,
    /// Whether the last Save was sent without its results, as the person chose
    /// for it alone.
    without_results: bool,
    /// The version of another computer that the person saves over.
    over: Option<u32>,
    /// The version of another computer that the person wants here, once the
    /// one of this computer is in the cloud.
    takes: Option<u32>,
    /// Why what it reads from other folders could not be copied last, which
    /// was said.
    not_copied: Option<String>,
}

/// What is sent of a project.
struct Outgoing {
    source: Source,
    design: Option<ContentDigest>,
    with_results: bool,
    /// Whether what it reads from other folders is copied first.
    copies: bool,
    /// Whether nothing is sent when the cloud has the same.
    only_if_new: bool,
}

/// Who is signed in, seen from the owner of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Nobody,
    /// The server has not said it yet.
    NotKnown,
    Owner,
}

pub(super) fn carry_out(cx: &mut Cx<'_, CloudFeature>, ask: Ask) {
    match ask {
        Ask::SaveToCloud {
            name,
            each_save,
            other_files,
        } => first::save_to_cloud(cx, name, each_save, other_files),
        Ask::OtherFiles(other_files) => choices::other_files(cx, other_files),
        Ask::EachSave(each_save) => choices::each_save(cx, each_save),
        Ask::SendAgain(each_save) => send_asked(cx, with_results(each_save)),
        Ask::OpenMine => cx.own.saves.facts.question = None,
        Ask::KeepMine => choices::keep_mine(cx),
        Ask::TakeFromCloud => choices::take_from_cloud(cx),
        Ask::KeepOnlyHere => choices::keep_only_here(cx),
        Ask::SaveToCloudAgain => choices::save_to_cloud_again(cx),
        Ask::Forget => {
            cx.own.saves.facts.asked = None;
            first::forget(&mut cx.own.saves.to_cloud);
        }
        _ => {}
    }
}

/// Send the last Save now, whatever a Save does otherwise, if the cloud does not
/// have it. A version of the list takes its place afterwards, so it may follow
/// `newest`, which another computer saved. What becomes of it is in
/// [`super::Facts::here`] from now on.
pub(super) fn send_now(cx: &mut Cx<'_, CloudFeature>, newest: u32) {
    let to_cloud = &cx.own.saves.to_cloud;
    let Some(front) = &to_cloud.front else {
        return;
    };
    let is_sent = front.record.unsent.is_none() && front.record.version.is_some();
    if is_sent || to_cloud.way_of(front.cloud).is_some() {
        return;
    }
    send_into_list(cx, newest);
    show_front(cx);
}

/// No version of the list takes the place of this computer's for now. So what
/// this computer saved does not go over the one of another computer later,
/// unless the person wanted that before.
pub(super) fn not_now(saves: &mut Saves) {
    let to_cloud = &mut saves.to_cloud;
    let Some(front) = to_cloud.front.as_ref().filter(|front| front.over.is_none()) else {
        return;
    };
    let (cloud, version) = (front.cloud, front.version());
    let after = (to_cloud.way_of(cloud)).and_then(|way| way.sending.order().after);
    if after.is_some_and(|after| after > version) {
        to_cloud.stop(cloud);
    }
}

pub(super) fn poll(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    let account = account(cx);
    let facts = &mut cx.own.saves.facts;
    if facts.computer.is_empty() {
        facts.computer = computer::name();
    }
    let has_plan_again = facts.account == Account::NoPlan && account == Account::Ready;
    facts.account = account;
    take_saves(cx);
    first::poll(cx);
    follow_front(cx);
    settle_ways(cx, ctx);
    copying::poll(cx);
    settle_check(cx);
    let saves = &mut cx.own.saves;
    let free = saves.facts.storage.map(free_in);
    let more_room = free.filter(|_| free > saves.to_cloud.free);
    saves.to_cloud.free = free;
    if let Some(front) = &saves.to_cloud.front
        && front.can_go_now(has_plan_again, more_room)
    {
        let with_results = with_results(front.record.each_save) && !front.without_results;
        send_front(cx, with_results);
    }
    settle_question(&mut cx.own.saves);
    sizes::poll(cx);
    show_connection(&mut cx.own.saves);
    show_front(cx);
}

impl Way {
    fn start(server: &crate::services::server::Server, records: Records, order: Order) -> Self {
        Self {
            sending: Sending::start(server, records, order),
            since: Instant::now(),
            waits: None,
        }
    }

    fn is_of(&self, cloud: CloudBinding) -> bool {
        cloud_of(self.sending.order()) == cloud
    }

    fn is_waiting(&self) -> bool {
        matches!(self.sending.stage(), Stage::UnderWay { waiting: true, .. })
    }

    fn said(&self) -> super::Sending {
        let saved_at = self.sending.order().saved_at.clone();
        let size = self.sending.size();
        match self.sending.stage() {
            Stage::UnderWay { waiting: true, .. } => super::Sending::Waits { saved_at, size },
            stage => super::Sending::UnderWay {
                bytes: match stage {
                    Stage::UnderWay { bytes, .. } => bytes,
                    // How it ended is taken in the next frame.
                    _ => None,
                },
                since: self.since,
                size,
                saved_at,
            },
        }
    }
}

impl Front {
    /// Whether a Save that is not in the cloud has to go there by itself. The
    /// first one always does: otherwise nothing of the project is there.
    fn sends(&self) -> bool {
        self.record.each_save.sends() || self.record.version.is_none()
    }

    /// Whether what was in the way of the last Save is gone: the plan allows it
    /// again, or the cloud has `more_room` than before.
    fn can_go_now(&self, has_plan_again: bool, more_room: Option<u64>) -> bool {
        match &self.last {
            super::Sending::NotSent { why, .. } => match why {
                NotSent::NoPlan => has_plan_again,
                NotSent::StorageFull { needs, .. } => more_room.is_some_and(|free| *needs <= free),
                _ => false,
            },
            _ => false,
        }
    }

    /// The version of the cloud that the file is, or was before it changed.
    fn version(&self) -> u32 {
        (self.record.version.as_ref()).map_or(0, |version| version.number)
    }

    /// Take what the records keep of the project now.
    fn read_again(&mut self, records: &Records) {
        self.changes = records.changes();
        let CloudBinding { id, account } = self.cloud;
        let Some(record) = records.read(&self.file, id, account) else {
            return;
        };
        let before = self.version();
        self.record = record;
        if self.version() == before {
            return;
        }
        // The version came from the cloud, or went there.
        self.check = None;
        if let Some(version) = &self.record.version
            && self.record.unsent.is_none()
        {
            self.last = super::Sending::Done {
                saved_at: version.saved_at.clone(),
            };
        }
    }

    /// What is said of its last Save, as long as none is on its way.
    fn said(&self) -> super::Sending {
        let unsent = self.record.unsent.clone().filter(|_| self.sends());
        match (self.who, unsent) {
            (Who::Owner, _) => self.last.clone(),
            (Who::Nobody, Some(saved_at)) => super::Sending::NotSent {
                why: NotSent::SignedOut,
                saved_at,
                size: 0,
            },
            (Who::NotKnown, Some(saved_at)) => super::Sending::Waits { saved_at, size: 0 },
            (_, None) => super::Sending::Quiet,
        }
    }
}

impl ToCloud {
    fn way_of(&self, cloud: CloudBinding) -> Option<&Way> {
        self.ways.iter().find(|way| way.is_of(cloud))
    }

    /// Give up what is on its way of a project. What is up already is used by
    /// its next Save.
    fn stop(&mut self, cloud: CloudBinding) {
        self.ways.retain(|way| {
            let goes_on = !way.is_of(cloud);
            if !goes_on {
                way.sending.stop();
            }
            goes_on
        });
        self.copying.take_if(|copying| copying.is_of(cloud));
    }

    /// The project in front, when it is this one.
    fn front_of(&mut self, cloud: CloudBinding) -> Option<&mut Front> {
        self.front.as_mut().filter(|front| front.cloud == cloud)
    }
}

impl Saves {
    /// What a computer knows that keeps its records in `folder`, when RSpice
    /// starts there.
    #[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
    pub fn at_start(folder: PathBuf) -> Self {
        Self {
            records: Records::in_folder(folder),
            ..Self::default()
        }
    }

    /// The name of a project that is being sent. Not one that only waits for
    /// the connection: nobody knows when that is back.
    pub fn is_sending(&self) -> Option<String> {
        let is_moving =
            |way: &&Way| matches!(way.sending.stage(), Stage::UnderWay { waiting: false, .. });
        let way = self.to_cloud.ways.iter().find(is_moving);
        let order = way
            .map(|way| way.sending.order())
            .or_else(|| self.copying())?;
        Some(order.name.clone())
    }

    /// The Save that waits for its copies.
    fn copying(&self) -> Option<&Order> {
        Some(&self.to_cloud.copying.as_ref()?.order)
    }

    /// The name of a project on its way, also when it waits for the
    /// connection.
    pub fn on_its_way(&self) -> Option<String> {
        let way = self.to_cloud.ways.first();
        let order = way
            .map(|way| way.sending.order())
            .or_else(|| self.copying())?;
        Some(order.name.clone())
    }

    /// Have RSpice quit once everything is sent, or not. It stays open when
    /// something is not sent.
    pub fn quit_when_sent(&mut self, quits: bool) {
        self.to_cloud.quits = quits;
    }

    /// Whether everything is sent that RSpice waited for to quit. Says it
    /// once.
    pub fn quits_now(&mut self) -> bool {
        self.on_its_way().is_none() && std::mem::take(&mut self.to_cloud.quits)
    }

    /// Say whether a Save that somebody asked for is not over yet.
    pub fn note_save(&mut self, goes_on: bool) {
        if let Some(first) = &mut self.to_cloud.first {
            first.goes_on = goes_on;
        }
        if let Some(copying) = &mut self.to_cloud.copying {
            copying.goes_on = goes_on;
        }
    }
}

fn cloud_of(order: &Order) -> CloudBinding {
    CloudBinding {
        id: order.project,
        account: order.account,
    }
}

fn account(cx: &Cx<'_, CloudFeature>) -> Account {
    let account = cx.own.account.snapshot();
    match account.phase {
        CloudSessionPhase::Active | CloudSessionPhase::Offline
            if account.cloud_feature_enabled(CLOUD_SAVES_FEATURE) =>
        {
            Account::Ready
        }
        CloudSessionPhase::Active => Account::NoPlan,
        // The server said what the plan has before it was out of reach.
        CloudSessionPhase::Offline if account.verified_at.is_some() => Account::NoPlan,
        CloudSessionPhase::Offline | CloudSessionPhase::Bootstrapping => Account::NotKnown,
        _ => Account::SignedOut,
    }
}

/// Who is signed in, seen from a project of `account`. `None` when it is
/// somebody else: for them the project is not in the cloud.
fn who(cx: &Cx<'_, CloudFeature>, account: Uuid) -> Option<Who> {
    let signed_in = (cx.own.account.server()).and_then(|server| server.signed_in());
    match signed_in {
        None => Some(Who::Nobody),
        Some(person) => match person.account {
            None => Some(Who::NotKnown),
            Some(person) => (person == account).then_some(Who::Owner),
        },
    }
}

/// The file of a project, and how its files are found.
#[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
fn source(cx: &Cx<'_, CloudFeature>, binding: &PersistenceBinding) -> Source {
    Source {
        file: file_of(binding),
        #[cfg(not(target_arch = "wasm32"))]
        folders: rspice_app_state::simulation::files_read::OwnFolders {
            libraries: cx.model.library_folders().to_vec(),
            variables: cx.model.preferences.path_variables().clone(),
        },
        #[cfg(target_arch = "wasm32")]
        binding: binding.clone(),
    }
}

/// Now, as the server writes a time.
fn now() -> String {
    crate::time_compat::checked_unix_epoch()
        .ok()
        .and_then(rfc3339)
        .unwrap_or_default()
}

/// Whether the results go along with a version. They do when a Save stays here
/// otherwise: such a version is sent so that nothing of it is lost.
fn with_results(each_save: EachSave) -> bool {
    each_save != EachSave::WithoutResults
}

/// Take what was saved since the last frame, and send it.
fn take_saves(cx: &mut Cx<'_, CloudFeature>) {
    for saved in cx.platform.project_lifecycle.take_finished_saves() {
        let Some(cloud) = saved.cloud else {
            continue;
        };
        let source = source(cx, &saved.binding);
        first::take(cx, cloud, &source.file);
        // For somebody else the project is not in the cloud. It is sent when
        // its owner opens it.
        let Some(who) = who(cx, cloud.account) else {
            continue;
        };
        let records = cx.own.saves.records.clone();
        let known = records.read(&source.file, cloud.id, cloud.account);
        let is_new = saved.is_new || (known.as_ref()).is_none_or(|known| known.unsent.is_some());
        let mut record = known.unwrap_or_else(|| {
            let name = cx.model.workspace.content.project.name().to_owned();
            Record::of_unknown_version(cloud.id, cloud.account, source.file.clone(), name)
        });
        if is_new {
            if saved.is_new || record.unsent.is_none() {
                record.unsent = Some(now());
            }
            let unsent = record.unsent.clone();
            keep(&records, &record, |kept| kept.unsent = unsent);
        } else if record.each_save != EachSave::WithResults {
            continue;
        }
        // This Save brought the copies, or the person was told why not.
        let has_copied =
            (cx.own.saves.to_cloud.copying_of(cloud)).is_some_and(copying::Copying::saves);
        let copies = is_new && !has_copied && copying::is_wanted(cx, &record);
        let to_cloud = &mut cx.own.saves.to_cloud;
        to_cloud.stop(cloud);
        let over = to_cloud.front_of(cloud).and_then(|front| {
            if is_new {
                front.last = super::Sending::Quiet;
            }
            front.over
        });
        if who == Who::Owner && (record.each_save.sends() || record.version.is_none()) {
            let outgoing = Outgoing {
                source,
                design: saved.design,
                with_results: with_results(record.each_save),
                copies,
                // A finished run writes its results into the file by itself.
                // So the cloud may not have them when there was nothing to
                // save.
                only_if_new: !is_new,
            };
            send(cx, outgoing, &record, over);
        }
    }
}

/// Change what is kept of a project, or keep `record` when nothing is.
fn keep(records: &Records, record: &Record, change: impl FnOnce(&mut Record)) {
    let Record {
        file,
        project,
        account,
        ..
    } = record;
    if records.read(file, *project, *account).is_some() {
        records.change(file, *project, *account, change);
    } else {
        // Without a record the files are compared instead.
        let _ = records.write(record);
    }
}

/// Send a project in place of what is on its way of it.
fn send(cx: &mut Cx<'_, CloudFeature>, outgoing: Outgoing, record: &Record, over: Option<u32>) {
    let Some(server) = cx.own.account.server() else {
        return;
    };
    let saves = &mut cx.own.saves;
    // A project that is not in the cloud follows no version.
    let known = record.version.as_ref().map(|version| version.number);
    let Outgoing {
        source,
        design,
        with_results,
        copies,
        only_if_new,
    } = outgoing;
    let order = Order {
        source,
        project: record.project,
        account: record.account,
        after: known.map(|known| known.max(over.unwrap_or(0))),
        name: record.name.clone(),
        computer: saves.facts.computer.clone(),
        with_results,
        saved_at: record.unsent.clone().unwrap_or_else(now),
        design,
        copies,
        only_if_new,
    };
    saves.to_cloud.stop(cloud_of(&order));
    let way = Way::start(server, saves.records.clone(), order);
    saves.to_cloud.ways.push(way);
}

/// Send the file of the project in front as it is. The project does not change
/// for it: nobody asked for anything.
fn send_front(cx: &mut Cx<'_, CloudFeature>, with_results: bool) {
    send_last_save(cx, with_results, false);
}

/// Send the project in front because the person asked for it. What it reads
/// from other folders is copied first, if they want that.
fn send_asked(cx: &mut Cx<'_, CloudFeature>, with_results: bool) {
    let front = cx.own.saves.to_cloud.front.as_ref();
    let copies = front.is_some_and(|front| copying::is_wanted(cx, &front.record));
    send_last_save(cx, with_results, copies);
}

fn send_last_save(cx: &mut Cx<'_, CloudFeature>, with_results: bool, copies: bool) {
    let front = cx.own.saves.to_cloud.front.as_ref();
    let over = front.and_then(|front| front.over);
    let Some(saved) = front_as_saved(cx) else {
        return;
    };
    let outgoing = Outgoing {
        with_results,
        copies,
        ..saved
    };
    if send_after(cx, outgoing, over)
        && let Some(front) = &mut cx.own.saves.to_cloud.front
    {
        front.last = super::Sending::Quiet;
    }
}

/// Send the project in front because a version of the list takes its place
/// afterwards. It goes over `newest` this once. What is said of its last Save
/// stays true until it is there.
fn send_into_list(cx: &mut Cx<'_, CloudFeature>, newest: u32) {
    if let Some(saved) = front_as_saved(cx) {
        send_after(cx, saved, Some(newest));
    }
}

/// The project in front as its last Save left it, for the cloud.
fn front_as_saved(cx: &Cx<'_, CloudFeature>) -> Option<Outgoing> {
    let lifecycle = &cx.platform.project_lifecycle;
    let front = cx.own.saves.to_cloud.front.as_ref()?;
    Some(Outgoing {
        source: source(cx, lifecycle.binding()?),
        design: lifecycle.saved_design(),
        with_results: with_results(front.record.each_save),
        copies: false,
        only_if_new: false,
    })
}

/// Returns whether the project is one that this person can send.
fn send_after(cx: &mut Cx<'_, CloudFeature>, outgoing: Outgoing, over: Option<u32>) -> bool {
    let front = cx.own.saves.to_cloud.front.as_mut();
    let Some(front) = front.filter(|front| front.who == Who::Owner) else {
        return false;
    };
    front.check = None;
    let record = front.record.clone();
    send(cx, outgoing, &record, over);
    true
}

/// Notice which project is in front, and whether what is kept of it changed.
fn follow_front(cx: &mut Cx<'_, CloudFeature>) {
    let lifecycle = &cx.platform.project_lifecycle;
    let is_own = lifecycle.is_open() && !cx.model.safe_mode.hosts_project();
    let cloud = (cx.model.workspace.content.cloud)
        // Its file does not say it yet.
        .filter(|cloud| is_own && !cx.own.saves.to_cloud.is_first(*cloud));
    let now = (lifecycle.binding().zip(cloud))
        .and_then(|(binding, cloud)| Some((file_of(binding), cloud, who(cx, cloud.account)?)));
    let saves = &mut cx.own.saves;
    if let (Some(front), Some((file, cloud, who))) = (&mut saves.to_cloud.front, &now)
        && (&front.file, front.cloud, front.who) == (file, *cloud, *who)
    {
        if front.changes != saves.records.changes() {
            front.read_again(&saves.records);
        }
        return;
    }
    if saves.to_cloud.front.take().is_some() {
        saves.facts.question = None;
        forget_choice(saves);
    }
    if let Some((file, cloud, who)) = now {
        open(cx, file, cloud, who);
    }
}

/// The project in `file` came in front. What was not sent goes out, and
/// otherwise the cloud is asked whether another computer saved it.
fn open(cx: &mut Cx<'_, CloudFeature>, file: PathBuf, cloud: CloudBinding, who: Who) {
    let name = cx.model.workspace.content.project.name().to_owned();
    let saves = &mut cx.own.saves;
    let known = saves.records.read(&file, cloud.id, cloud.account);
    let record = known.unwrap_or_else(|| {
        let record = Record::of_unknown_version(cloud.id, cloud.account, file.clone(), name);
        // Without a record the files are compared the next time too.
        let _ = saves.records.write(&record);
        record
    });
    let is_under_way =
        saves.to_cloud.way_of(cloud).is_some() || saves.to_cloud.copying_of(cloud).is_some();
    let front = saves.to_cloud.front.insert(Front {
        file,
        cloud,
        who,
        record,
        changes: saves.records.changes(),
        last: super::Sending::Quiet,
        check: None,
        without_results: false,
        over: None,
        takes: None,
        not_copied: None,
    });
    if who != Who::Owner || is_under_way {
        return;
    }
    let record = front.record.clone();
    if record.version.is_none() || (record.unsent.is_some() && front.sends()) {
        send_front(cx, with_results(record.each_save));
        return;
    }
    let lifecycle = &cx.platform.project_lifecycle;
    let design = lifecycle.saved_design();
    let source = lifecycle.binding().map(|binding| source(cx, binding));
    if let (Some(server), Some(source)) = (cx.own.account.server(), source)
        && let Some(front) = &mut cx.own.saves.to_cloud.front
    {
        let opened = Opened {
            source,
            record,
            design,
        };
        front.check = Some(Checking::start(server, opened));
    }
}

/// Take what became of the Saves on their way.
fn settle_ways(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    let to_cloud = &mut cx.own.saves.to_cloud;
    let is_under_way = |way: &Way| matches!(way.sending.stage(), Stage::UnderWay { .. });
    let (under_way, ended) =
        (std::mem::take(&mut to_cloud.ways).into_iter()).partition(is_under_way);
    to_cloud.ways = under_way;
    let ended: Vec<Way> = ended;
    for way in ended {
        let order = way.sending.order();
        match way.sending.stage() {
            Stage::UnderWay { .. } | Stage::Stopped | Stage::NothingNew => {}
            Stage::HasToCopy => copying::begin(cx, order),
            Stage::Sent(version) => sent(cx, order, &version),
            Stage::NotSent(why) => not_sent(cx, order, way.sending.size(), why),
        }
    }
    choices::settle_waiting(&mut cx.own.saves, ctx);
}

fn sent(cx: &mut Cx<'_, CloudFeature>, order: &Order, version: &ProjectVersion) {
    super::from_cloud::has_new_version(cx, order.project, version);
    let saves = &mut cx.own.saves;
    let Some(front) = saves.to_cloud.front_of(cloud_of(order)) else {
        return;
    };
    front.read_again(&saves.records);
    front.over = None;
    if front.record.unsent.is_none() {
        front.last = super::Sending::Done {
            saved_at: version.saved_at.clone(),
        };
    }
    if saves.facts.question == Some(Question::Deleted) {
        saves.facts.question = None;
    }
    choices::mine_is_sent(cx);
}

fn not_sent(cx: &mut Cx<'_, CloudFeature>, order: &Order, size: u64, why: Why) {
    let saves = &mut cx.own.saves;
    // RSpice stays open to say it.
    saves.to_cloud.quits = false;
    let reason = reason(&why);
    let Some(front) = saves.to_cloud.front_of(cloud_of(order)) else {
        let words = format!(
            "“{}” is not in the cloud as you saved it last. {}",
            order.name,
            sentence(&reason)
        );
        (cx.model).report_warning("Not saved in the cloud", words);
        return;
    };
    front.read_again(&saves.records);
    let here = Local {
        saved_at: order.saved_at.clone(),
        size,
    };
    front.last = not_sent_because(reason.clone(), &here);
    front.without_results = !order.with_results;
    match why {
        Why::SavedElsewhere(cloud) => {
            front.over = None;
            forget_choice(saves);
            let here = local(saves, here);
            saves.facts.question = Some(Question::SavedElsewhere { cloud, here });
        }
        Why::Deleted => {
            forget_choice(saves);
            saves.facts.question = Some(Question::Deleted);
        }
        _ => choices::mine_is_not_sent(saves, &sentence(&reason)),
    }
}

/// Take what the cloud says of the project that was opened.
fn settle_check(cx: &mut Cx<'_, CloudFeature>) {
    let saves = &mut cx.own.saves;
    let Some(front) = &mut saves.to_cloud.front else {
        return;
    };
    let Some(answer) = front.check.as_ref().and_then(Checking::take) else {
        return;
    };
    front.check = None;
    let stands = match answer {
        Ok(stands) => stands,
        Err(Unknown::Cloud(failure)) => {
            log::warn!("the cloud was not asked about the open project: {failure:?}");
            return;
        }
        Err(Unknown::Here(why)) => {
            log::warn!("the open project was not compared with the cloud: {why}");
            return;
        }
    };
    let CloudBinding { id, account } = front.cloud;
    let mut change = |change: &mut dyn FnMut(&mut Record)| {
        (saves.records).change(&front.file, id, account, |kept| {
            kept.name.clone_from(&stands.name);
            change(kept);
        });
        front.read_again(&saves.records);
    };
    match stands.how {
        How::Newest(version) => {
            change(&mut |kept| {
                kept.version = Some(version.clone());
                kept.unanswered.clear();
            });
            if front.record.unsent.is_none() {
                front.last = super::Sending::Done {
                    saved_at: version.saved_at.clone(),
                };
            }
        }
        How::Unsent(here) => {
            change(&mut |kept| {
                kept.unsent.get_or_insert_with(|| here.saved_at.clone());
            });
            if front.sends() {
                let with_results = with_results(front.record.each_save);
                send_front(cx, with_results);
            }
        }
        How::Newer {
            cloud,
            here,
            download_bytes,
        } => {
            change(&mut |_| {});
            let here = local(saves, here);
            saves.facts.question = Some(Question::Newer {
                cloud,
                here,
                download_bytes: Some(download_bytes),
            });
        }
        How::SavedElsewhere { cloud, here } => {
            change(&mut |_| {});
            front.last = not_sent_because(NotSent::SavedElsewhere(newer(&cloud)), &here);
            let here = local(saves, here);
            saves.facts.question = Some(Question::SavedElsewhere { cloud, here });
        }
        How::Deleted => {
            let here = Local {
                saved_at: front.record.unsent.clone().unwrap_or_default(),
                size: 0,
            };
            front.last = not_sent_because(NotSent::Deleted, &here);
            saves.facts.question = Some(Question::Deleted);
        }
    }
}

/// A question is over when this computer has that version or a later one.
fn settle_question(saves: &mut Saves) {
    if saves.facts.asked.is_some() || saves.facts.download.is_some() {
        return;
    }
    let version = (saves.to_cloud.front.as_ref()).map_or(0, Front::version);
    saves.facts.question.take_if(|question| match question {
        Question::Newer { cloud, .. } | Question::SavedElsewhere { cloud, .. } => {
            cloud.number <= version
        }
        Question::Deleted => false,
    });
}

/// The person's answer to a question is not carried out any more.
fn forget_choice(saves: &mut Saves) {
    if let Some(front) = &mut saves.to_cloud.front {
        front.takes = None;
    }
    (saves.facts.asked).take_if(|asked| asked.what == AskedFor::Choice);
}

/// Say whether the server is reached, as long as something asks it.
fn show_connection(saves: &mut Saves) {
    let to_cloud = &mut saves.to_cloud;
    let check = (to_cloud.front.as_ref()).and_then(|front| front.check.as_ref());
    let waits = check.is_some_and(Checking::waiting) || to_cloud.ways.iter().any(Way::is_waiting);
    if waits || to_cloud.waited {
        saves.facts.no_connection = waits;
    }
    to_cloud.waited = waits;
}

/// Write what the windows and the title bar show of the project in front.
fn show_front(cx: &mut Cx<'_, CloudFeature>) {
    let is_open = cx.platform.project_lifecycle.is_open();
    let safe_mode = &cx.model.safe_mode;
    let refused = (safe_mode.guest_save_refusal(false)).or_else(|| safe_mode.read_only_reason());
    let saves = &mut cx.own.saves;
    let to_cloud = &saves.to_cloud;
    let cloud = to_cloud.front.as_ref().map(|front| InCloud {
        id: front.cloud.id,
        name: front.record.name.clone(),
        each_save: front.record.each_save,
        sending: match (
            to_cloud.way_of(front.cloud),
            to_cloud.copying_of(front.cloud),
        ) {
            (Some(way), _) => way.said(),
            (None, Some(copying)) => super::Sending::UnderWay {
                bytes: None,
                since: copying.since,
                size: 0,
                saved_at: copying.order.saved_at.clone(),
            },
            (None, None) => front.said(),
        },
        without: match front.record.other_files {
            Some(OtherFiles::Leave) => Vec::new(),
            _ => front.record.without.clone(),
        },
    });
    saves.facts.here = is_open.then(|| {
        let mut here = Here {
            name: cx.model.workspace.content.project.name().to_owned(),
            refused,
            cloud,
            ..Here::default()
        };
        to_cloud.sizes.show(saves.facts.storage, &mut here);
        here
    });
}

fn not_sent_because(why: NotSent, here: &Local) -> super::Sending {
    super::Sending::NotSent {
        why,
        saved_at: here.saved_at.clone(),
        size: here.size,
    }
}

fn newer(version: &ProjectVersion) -> NewerSave {
    NewerSave {
        number: version.number,
        computer: version.computer.clone(),
        saved_at: version.saved_at.clone(),
    }
}

fn local(saves: &Saves, here: Local) -> LocalVersion {
    LocalVersion {
        computer: saves.facts.computer.clone(),
        saved_at: here.saved_at,
        size_bytes: here.size,
    }
}

fn reason(why: &Why) -> NotSent {
    match why {
        Why::SavedElsewhere(version) => NotSent::SavedElsewhere(newer(version)),
        Why::StorageFull { needs, free } => NotSent::StorageFull {
            needs: *needs,
            free: *free,
        },
        Why::NoPlan => NotSent::NoPlan,
        Why::SignedOut => NotSent::SignedOut,
        Why::Deleted => NotSent::Deleted,
        Why::Failed(why) => NotSent::Failed(why.clone()),
    }
}

/// Why a Save is not in the cloud, as a sentence.
fn sentence(why: &NotSent) -> String {
    match why {
        NotSent::SavedElsewhere(newer) => format!(
            "{} saved it too. RSpice asks which one you want when you open it.",
            newer.computer
        ),
        NotSent::StorageFull { .. } => "There is not enough room in the cloud.".to_owned(),
        NotSent::NoPlan => "Your plan does not include saving in the cloud.".to_owned(),
        NotSent::SignedOut => "You are not signed in any more.".to_owned(),
        NotSent::Deleted => "It was deleted from the cloud.".to_owned(),
        NotSent::Failed(why) => why.clone(),
    }
}

/// The project as a save reads it.
fn lifecycle_view<'a>(cx: &'a Cx<'_, CloudFeature>) -> LifecycleView<'a> {
    LifecycleView {
        model: cx.model,
        platform: cx.platform,
        workspace: cx.wb.workspace,
        presentation: cx.peers.results().saved_presentation(),
    }
}
