//! Serving paired [Remote device]s (plan Step C): their control stream
//! (`Hello` → `Welcome`, heartbeats, session status) and one stream per
//! session they open, fed by each session's [Session fan-out].
//!
//! Tauri-free: what it needs from the app comes through [`ServeHost`], and
//! the daemon's events come in through [`Serve::on_event`] from each
//! session's [Daemon client] reader, which must never wait here: everything
//! it touches is a short lock or a wake-up, and the network writes happen on
//! the streams' own tasks.
//!
//! Lock order, outermost first: a session's gate (the app's session writers) → the
//! control map (`Inner::controls`) → a device's `ControlOut` queue. The
//! writers call [`Serve::broadcast_control`] under a gate's lock, so it only
//! takes the two inner locks and never calls the app ([`ServeHost`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::framed::{MessageReader, MessageWriter};
use crate::host::RemoteLink;
use kriyon_core::cli_dialog::DialogState;
use kriyon_remote::audit::{AuditEvent, SignInEnd};
use kriyon_remote::authorize::{
    authorize, Dialog, HostFacts, PendingWrite, ProjectFolder, SessionView, Stream,
};
use kriyon_remote::codec::{encode, Decoded};
use kriyon_remote::compress::Packer;
use kriyon_remote::control::{Change, Control};
use kriyon_remote::entries::{EntryBook, EntryReader};
use kriyon_remote::fanout::{pack_snapshot, Pop, RequesterId, SessionFanout, SnapshotToPack};
use kriyon_remote::history::MAX_HISTORY;
use kriyon_remote::link_policy::{CloseCode, Counted, Pace};
use kriyon_remote::message::{
    EndpointId, EntriesUnavailable, FromDevice, PlanUsage, ProjectInfo, RefuseReason, Role,
    SessionInfo, SignInAnswer, ToDevice,
};
use kriyon_remote::queue::{ControlQueue, CONTROL_QUEUE_LIMIT, SESSION_QUEUE_LIMIT};
use parking_lot::Mutex;
use tokio::sync::Notify;

use kriyon_core::daemon::DaemonEvent;

/// Whether `message` is a write (typing, compose, resize): its answer is
/// what the device waits on, as it would on an `InputAck`.
fn is_write(message: &Decoded<FromDevice>) -> bool {
    write_id(message).is_some()
}

/// `message` with an `Input`'s `seen_seq` held to `sent`, the newest update
/// the device was given (none: 0): a device can't have drawn more, so it
/// can't claim to have seen a dialog it never got.
fn held_to_sent(message: Decoded<FromDevice>, sent: Option<u64>) -> Decoded<FromDevice> {
    match message {
        Decoded::Message(FromDevice::Input {
            run,
            epoch,
            seen_seq,
            bytes,
            write_id,
        }) => Decoded::Message(FromDevice::Input {
            run,
            epoch,
            seen_seq: seen_seq.min(sent.unwrap_or(0)),
            bytes,
            write_id,
        }),
        other => other,
    }
}

/// The device's id for `message` if it is a write: its answer carries it.
fn write_id(message: &Decoded<FromDevice>) -> Option<u32> {
    match message {
        Decoded::Message(message) => write_id_of(message),
        Decoded::Unknown { .. } => None,
    }
}

fn write_id_of(message: &FromDevice) -> Option<u32> {
    match message {
        FromDevice::Input { write_id, .. }
        | FromDevice::Compose { write_id, .. }
        | FromDevice::Resize { write_id, .. } => Some(*write_id),
        _ => None,
    }
}

/// A refusal of `message`: a write's names it ([`ToDevice::WriteRefused`]).
fn refused(message: &Decoded<FromDevice>, reason: RefuseReason) -> ToDevice {
    match write_id(message) {
        Some(write_id) => ToDevice::WriteRefused { write_id, reason },
        None => ToDevice::Refused { reason },
    }
}

/// How often the main loop's tick looks at the project list.
const PROJECTS_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

pub use kriyon_remote::message::{MIN_PROTOCOL_MINOR, PROTOCOL_MINOR};

/// One live session as the host's one check sees it.
#[derive(Clone, Debug)]
pub struct LiveSession {
    pub run: u64,
    pub control: Control,
    pub dialog: Dialog,
    pub size: (u16, u16),
}

/// Where the app answers a [Shared sign-in] (ADR-0067), once the person
/// said yes or no. Dropped unanswered, the device hears `Declined`.
pub type SignInReply = tokio::sync::oneshot::Sender<SignInAnswer>;

/// How long a [Shared sign-in] waits for the person: the device's code
/// runs out after 10 minutes anyway.
pub const SIGN_IN_ASK_WAIT: Duration = Duration::from_mins(10);

/// What serving needs from the app.
pub trait ServeHost: Send + Sync + 'static {
    /// The name `Welcome` gives the host.
    fn host_name(&self) -> String;
    /// The host's [Session list].
    fn sessions(&self) -> Vec<SessionInfo>;
    /// A live session (its daemon named its run), for the check.
    fn session(&self, id: &str) -> Option<LiveSession>;
    /// Whether any remote device has session `id` open (an [Onlooker]).
    fn set_onlooked(&self, id: &str, onlooked: bool);
    /// Keep paired `device`'s push token, sealed to the sender's key
    /// `key_id` (spec §10), in place of any it gave before.
    fn set_push_token(&self, device: &EndpointId, key_id: u32, sealed: Vec<u8>);
    /// Delete `device`'s sealed push token: it turned its alerts off.
    fn forget_push_token(&self, device: &EndpointId);
    /// Controller `device` asks to be signed in to our relay with this
    /// host's account, by approving its `user_code` ([Shared sign-in],
    /// ADR-0067): ask the person, approve, and say how it ended on `answer`.
    /// Never blocks on the person. By default there is no relay here.
    fn relay_sign_in_ask(&self, _device: &EndpointId, _user_code: String, answer: SignInReply) {
        let _ = answer.send(SignInAnswer::HostSignedOut);
    }
    /// Session `id`'s [Readable view] entries, every one
    /// (`kriyon_core::readable::all_entries`: the window is cut here, and
    /// older pages come from the rest), or `Unchanged` when nothing they
    /// come from changed since the build `stamp` names. Blocking: it may
    /// read the transcript. None by default.
    fn entries(&self, _id: &str, _stamp: Option<u64>) -> EntriesBuilt {
        EntriesBuilt::Unavailable(EntriesUnavailable::CompanionOff)
    }
    /// Record `event` in the host's [Remote audit log] (stderr unless told
    /// otherwise): refusals, remote starts, added projects, shared sign-ins.
    /// Never given a message's payload.
    fn audit(&self, event: AuditEvent) {
        let at_secs = u64::try_from(super::now_ms() / 1000).unwrap_or_default();
        eprintln!("kriyon: remote audit: {}", event.line(at_secs));
    }
    /// The projects a session can be started in, for devices' pickers.
    fn projects(&self) -> Vec<ProjectInfo>;
    /// The host account's [Plan limits], as the desktop shows them. Read on
    /// every tick: from memory, never a file. None known by default.
    fn usage(&self) -> PlanUsage {
        PlanUsage::default()
    }
    /// Saved project `project_id`'s folder, checked against the [Approved
    /// root]s, for a remote start's check.
    fn project_folder(&self, project_id: &str) -> ProjectFolder;
    /// The session `device`'s start `request_id` already made, if any (kept a
    /// day): a resend gets it back.
    fn started(
        &self,
        device: &EndpointId,
        request_id: &[u8; 16],
    ) -> Option<Result<String, RefuseReason>>;
    /// Start a session as `device` asked (its check already passed): the
    /// new session's id, or the one this request already started.
    fn start_session(
        &self,
        device: EndpointId,
        start: RemoteStart,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, RefuseReason>> + Send>>;
    /// A device's typing into session `id`, checked again atomically with
    /// the write: whether it reached the PTY.
    ///
    /// # Errors
    /// Why it was refused.
    fn device_input(
        &self,
        id: &str,
        device: &EndpointId,
        role: Role,
        write: &PendingWrite,
        bytes: &[u8],
    ) -> Result<bool, RefuseReason>;
    /// A device's resize of session `id`, checked again likewise: whether
    /// the PTY took it.
    ///
    /// # Errors
    /// Why it was refused.
    fn device_resize(
        &self,
        id: &str,
        device: &EndpointId,
        role: Role,
        write: &PendingWrite,
        size: (u16, u16),
    ) -> Result<bool, RefuseReason>;
    /// `device`'s role now: the one its connection was made with, never
    /// more than the person has left it since (removed: `None`). Read by
    /// every check, so a removal or demotion counts at once, before its
    /// connection closes.
    fn role_now(&self, device: &EndpointId, connected: Role) -> Option<Role>;
    /// `device` went away: control of every session it held goes back to the
    /// host, which tells every device. May block.
    fn release(&self, device: &EndpointId);
    /// `device` gives back control of session `id`, if it holds it: as
    /// [`ServeHost::release`] for that one session. May block.
    fn give_back(&self, id: &str, device: &EndpointId);
    /// The folders inside `path`, or inside the home folder for `None`, for
    /// a Controller's [Folder browsing] (ADR-0068): `path` checked first
    /// against the home folder alone (`kriyon_core::folder::check_folder`).
    /// Blocking: it reads the disk.
    ///
    /// # Errors
    /// [`RefuseReason::FolderNotAllowed`] for a path the check refuses, or a
    /// folder that can't be read.
    fn list_folders(&self, path: Option<&str>) -> Result<FolderListing, RefuseReason>;
    /// Save the folder `path` as a project, or first make the one folder
    /// `new_folder` inside it and save that, held to the same check as
    /// [`ServeHost::list_folders`]: the project's id, an existing one's when
    /// the folder is a project already. The desktop shows it at once.
    /// Blocking: it touches the disk and the store.
    ///
    /// # Errors
    /// [`RefuseReason::FolderNotAllowed`] when the check refuses, or the
    /// folder can't be made or saved.
    fn add_project(&self, path: &str, new_folder: Option<&str>) -> Result<String, RefuseReason>;
}

pub use kriyon_remote::message::FolderListing;

/// What a daemon event changed that the session's gate must hear.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventNote {
    /// The daemon named a [Session run].
    pub run: Option<u64>,
    /// A dialog appeared, changed or closed: its state now, and the `seq` of
    /// the update that drew it.
    pub dialog: Option<(DialogState, u64)>,
    /// Claude Code's [Input box] filled (`true`) or emptied.
    pub input_box: Option<bool>,
}

/// One served session: its fan-out, how to ask its daemon for a snapshot,
/// its size now, and the writer task of every device stream on it.
struct Served {
    fanout: Mutex<SessionFanout>,
    ask: Box<dyn Fn(DaemonAsk) + Send + Sync>,
    size: Box<dyn Fn() -> (u16, u16) + Send + Sync>,
    wakers: Mutex<HashMap<EndpointId, Arc<Notify>>>,
    /// The session closed: its device streams finish.
    ended: std::sync::atomic::AtomicBool,
    /// Snapshots to compress, on the session's own packing thread (one
    /// thread, one compressor, reused), never the daemon's reader.
    packs: Mutex<Option<std::sync::mpsc::SyncSender<SnapshotToPack>>>,
    /// The devices reading the session as [Readable view] entries, and the
    /// entries, numbered. Lock order: readers, then the book, then the
    /// fan-out.
    readers: Mutex<HashMap<EndpointId, EntryReader>>,
    book: Mutex<EntryBook>,
    /// Readers of devices that stopped reading, kept so one back sends only
    /// what changed meanwhile ([`EntryReader::resume`]); with whether its
    /// stream is still the one it read on. Locked after `readers`.
    parked: Mutex<HashMap<EndpointId, (EntryReader, bool)>>,
    /// The session's entries thread is running ([`reading`]).
    reading: std::sync::atomic::AtomicBool,
    /// The [Output history] asked of the daemon and not yet answered, and
    /// the devices waiting for it (spec §6).
    history: Mutex<Option<HistoryAsk>>,
    /// The earlier output each device waits for now, by its ask's number:
    /// one being sent for an older ask stops.
    history_wanted: Mutex<HashMap<EndpointId, u32>>,
    /// The id the next history ask goes with.
    next_history: std::sync::atomic::AtomicU32,
    /// Each device's opens of this session ([`Opens`]); kept across its
    /// streams, which is the point.
    opens: Mutex<HashMap<EndpointId, Opens>>,
}

/// One device's opens of one session. With its screen, an open costs a whole
/// snapshot, so they are paced ([`OPEN_BURST`]); and a session has one stream
/// a device, so the newest open is the one that counts: it takes the turn of
/// one still waiting, which then opens nothing.
struct Opens {
    pace: Pace,
    /// How many opens came: the last is the newest.
    came: u64,
    /// The turn an open is waiting for.
    turn: Option<Instant>,
}

impl Opens {
    fn new() -> Self {
        Self {
            pace: Pace::new(kriyon_remote::screen::RESYNC_EVERY, OPEN_BURST),
            came: 0,
            turn: None,
        }
    }

    /// One more open came at `now`: which it is, and how long it waits.
    fn came(&mut self, screen: bool, now: Instant) -> (u64, Duration) {
        self.came += 1;
        if !screen {
            return (self.came, Duration::ZERO);
        }
        let turn = match self.turn {
            Some(turn) if turn > now => turn,
            _ => now + self.pace.hold(now),
        };
        self.turn = (turn > now).then_some(turn);
        (self.came, turn.saturating_duration_since(now))
    }

    /// Whether open `mine` is still the newest, once its turn has come.
    fn newest(&self, mine: u64) -> bool {
        self.came == mine
    }
}

/// What a session's daemon is asked for, for its devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonAsk {
    /// A [Screen snapshot] for requester `id`.
    Snapshot(RequesterId),
    /// The [Output history], for `id`.
    History(RequesterId),
}

/// An [Output history] on its way from the daemon.
struct HistoryAsk {
    id: RequesterId,
    asked: Instant,
    /// Each device waiting, with the number it asked with and whether it
    /// wants the newest part alone.
    waiters: Vec<(EndpointId, u32, bool)>,
    bytes: Vec<u8>,
}

/// How many times in a row a device may open one session with its screen
/// before its opens are paced to one every `RESYNC_EVERY`: each makes the
/// daemon draw the whole screen and the host pack it, as a `Resync` does.
/// Enough for a person going in and out of a session; a device that
/// reopens nonstop only waits.
const OPEN_BURST: u32 = 4;

/// How long a history ask is waited for before another is made: a daemon
/// built before histories never answers (ADR-0060).
const HISTORY_WAIT: Duration = Duration::from_secs(10);

/// How long a part of a history waits for the device's queue to empty
/// before the rest is dropped (the device asks again).
const HISTORY_PART_WAIT: Duration = Duration::from_secs(30);

impl Served {
    /// Bring every reader up to the book: through each device's session
    /// queue, beside its screen. A queue dropped since starts its reader
    /// over; one that overflows asks for a fresh snapshot and starts over
    /// at the next round.
    fn send_entries(&self) {
        let mut readers = self.readers.lock();
        let book = self.book.lock();
        let mut asks = Vec::new();
        let mut sent = Vec::new();
        for (device, reader) in readers.iter_mut() {
            let mut fanout = self.fanout.lock();
            if fanout.dropped(device) {
                reader.start_over();
            }
            let messages = reader.next(&book);
            if messages.is_empty() {
                continue;
            }
            for frame in messages.iter().filter_map(|message| encode(message).ok()) {
                if let Err(ask) = fanout.send(device, frame) {
                    // Its queue was dropped: what is left goes next round,
                    // from a reset.
                    asks.extend(ask);
                    fanout.dropped(device);
                    reader.start_over();
                    break;
                }
            }
            sent.push(*device);
        }
        drop(book);
        drop(readers);
        self.ask_all(asks);
        self.wake(&sent);
    }

    /// Answer reading `device`'s `OlderEntries` with the page it asks for,
    /// after bringing it up to the book: the page then joins up with the
    /// window it has. A device not reading gets nothing.
    fn send_older(&self, device: EndpointId, request: u32, below: u64, cursor: &str) {
        let mut readers = self.readers.lock();
        let Some(reader) = readers.get_mut(&device) else {
            return;
        };
        let book = self.book.lock();
        let mut fanout = self.fanout.lock();
        if fanout.dropped(&device) {
            reader.start_over();
        }
        let mut messages = reader.next(&book);
        messages.push(book.older(request, below, cursor));
        let mut asks = Vec::new();
        for frame in messages.iter().filter_map(|message| encode(message).ok()) {
            if let Err(ask) = fanout.send(&device, frame) {
                // Its queue was dropped: it starts over from a reset, which
                // drops the page asked too.
                asks.extend(ask);
                fanout.dropped(&device);
                reader.start_over();
                break;
            }
        }
        drop(fanout);
        drop(book);
        drop(readers);
        self.ask_all(asks);
        self.wake(&[device]);
    }

    /// Wait for `device`'s turn to open this session (a snapshot for each
    /// open with its screen: paced, as `Resync`s are). `false` when the
    /// device opened it again meanwhile: this open is not the one any more.
    async fn open_turn(&self, device: EndpointId, screen: bool) -> bool {
        let (mine, hold) = self
            .opens
            .lock()
            .entry(device)
            .or_insert_with(Opens::new)
            .came(screen, Instant::now());
        if hold.is_zero() {
            return true;
        }
        tokio::time::sleep(hold).await;
        self.opens
            .lock()
            .get(&device)
            .is_some_and(|opens| opens.newest(mine))
    }

    /// `device` asks for the [Output history] with `request` (its `newest`
    /// part alone, or all): it waits for the one asked of the daemon
    /// already, or a new ask is made (one asked too long ago is given up on,
    /// its waiters kept for the new one).
    fn request_history(&self, device: EndpointId, request: u32, newest: bool) {
        self.history_wanted.lock().insert(device, request);
        let ask = {
            let mut history = self.history.lock();
            // A device waits for one answer at a time: its newer ask takes
            // the place of its older one, so the waiters never outgrow the
            // devices.
            match history.as_mut() {
                Some(asked) if asked.asked.elapsed() < HISTORY_WAIT => {
                    asked.waiters.retain(|(waiting, ..)| *waiting != device);
                    asked.waiters.push((device, request, newest));
                    None
                }
                _ => {
                    let id = self.next_history.fetch_add(1, Ordering::Relaxed);
                    let mut waiters = history.take().map_or_else(Vec::new, |gone| gone.waiters);
                    waiters.retain(|(waiting, ..)| *waiting != device);
                    waiters.push((device, request, newest));
                    *history = Some(HistoryAsk {
                        id,
                        asked: Instant::now(),
                        waiters,
                        bytes: Vec::new(),
                    });
                    Some(id)
                }
            }
        };
        if let Some(id) = ask {
            (self.ask)(DaemonAsk::History(id));
        }
    }

    /// Part of the history the daemon sends for `id`: the newest
    /// [`MAX_HISTORY`] kept.
    fn history_part(&self, id: RequesterId, bytes: &[u8]) {
        if let Some(asked) = self.history.lock().as_mut().filter(|asked| asked.id == id) {
            asked.bytes.extend_from_slice(bytes);
            let extra = asked.bytes.len().saturating_sub(MAX_HISTORY);
            if extra > 0 {
                asked.bytes.drain(..extra);
            }
        }
    }

    /// The daemon's history for `id` is all in: packed and sent to every
    /// device waiting, on a thread of its own, never the daemon's reader.
    fn history_end(self: &Arc<Self>, id: RequesterId) {
        let done = {
            let mut history = self.history.lock();
            if history.as_ref().is_some_and(|asked| asked.id == id) {
                history.take()
            } else {
                None
            }
        };
        let Some(done) = done else {
            return;
        };
        let weak = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("kriyon-remote-history".into())
            .spawn(move || send_history(&weak, done));
    }

    /// Tell every reader there are no entries, and forget them: each asks
    /// again when it reopens the readable view.
    fn entries_unavailable(&self, reason: EntriesUnavailable) {
        let readers: Vec<EndpointId> = self
            .readers
            .lock()
            .drain()
            .map(|(device, _)| device)
            .collect();
        let Ok(frame) = encode(&ToDevice::EntriesUnavailable { reason }) else {
            return;
        };
        let mut asks = Vec::new();
        {
            let mut fanout = self.fanout.lock();
            for device in &readers {
                asks.extend(fanout.send(device, frame.clone()).err().flatten());
            }
        }
        self.ask_all(asks);
        self.wake(&readers);
    }

    fn wake(&self, devices: &[EndpointId]) {
        let wakers = self.wakers.lock();
        for device in devices {
            if let Some(wake) = wakers.get(device) {
                wake.notify_one();
            }
        }
    }
}

/// How often a session being read is looked at for new or changed entries:
/// at most two batches a second per device (spec §6).
pub const ENTRIES_EVERY: Duration = Duration::from_millis(500);

/// The entries thread of `served`, session `id`: while a device reads it,
/// build its entries when they changed and send each reader what it lacks.
/// It ends when nobody reads, or the session went.
fn reading(served: &std::sync::Weak<Served>, host: &Arc<dyn ServeHost>, id: &str) {
    let mut stamp = None;
    loop {
        let Some(served) = served.upgrade() else {
            return;
        };
        if served.ended.load(Ordering::Relaxed) || served.readers.lock().is_empty() {
            served.reading.store(false, Ordering::Relaxed);
            // A reader that came in meanwhile keeps this going, unless it
            // started a thread of its own.
            if served.ended.load(Ordering::Relaxed)
                || served.readers.lock().is_empty()
                || served.reading.swap(true, Ordering::Relaxed)
            {
                return;
            }
        }
        match host.entries(id, stamp) {
            EntriesBuilt::Unchanged | EntriesBuilt::Waiting => {}
            EntriesBuilt::Unavailable(reason) => {
                stamp = None;
                served.entries_unavailable(reason);
            }
            EntriesBuilt::Built {
                stamp: now,
                entries,
            } => {
                stamp = Some(now);
                served.book.lock().update(entries);
            }
        }
        served.send_entries();
        drop(served);
        std::thread::sleep(ENTRIES_EVERY);
    }
}

/// One device's asks for earlier output on one session stream, taken up one
/// per [`HISTORY_EVERY`](kriyon_remote::history::HISTORY_EVERY): each costs
/// the daemon's whole history. An ask that has to wait does so off the
/// stream, so what the device sends next (what it types) is read meanwhile,
/// and a newer ask takes its place: a device waits for one answer at a time.
struct HistoryAsks {
    served: Arc<Served>,
    device: EndpointId,
    pace: Pace,
    /// The ask waiting its turn, and when that is.
    waiting: Option<(Instant, tokio::task::JoinHandle<()>)>,
}

impl HistoryAsks {
    fn new(served: Arc<Served>, device: EndpointId) -> Self {
        Self {
            served,
            device,
            pace: Pace::new(kriyon_remote::history::HISTORY_EVERY, 1),
            waiting: None,
        }
    }

    /// Take up the device's ask `request`: now if its turn has come, else
    /// in the turn of the ask it replaces, or the next one.
    fn take_up(&mut self, request: u32, newest: bool) {
        let now = Instant::now();
        let turn = match self.waiting.take() {
            Some((turn, replaced)) if !replaced.is_finished() => {
                replaced.abort();
                turn
            }
            _ => now + self.pace.hold(now),
        };
        if turn <= now {
            self.served.request_history(self.device, request, newest);
            return;
        }
        let served = Arc::clone(&self.served);
        let device = self.device;
        let waits = tokio::spawn(async move {
            tokio::time::sleep(turn.saturating_duration_since(Instant::now())).await;
            served.request_history(device, request, newest);
        });
        self.waiting = Some((turn, waits));
    }
}

impl Drop for HistoryAsks {
    /// The stream is over: an ask still waiting is for no one.
    fn drop(&mut self) {
        if let Some((_, waits)) = self.waiting.take() {
            waits.abort();
        }
    }
}

/// Pack the history `done` once and send it to each device waiting, one
/// part at a time: each waits for that device's queue to empty, so a big
/// history never overflows it and screen updates keep flowing between.
fn send_history(served: &std::sync::Weak<Served>, done: HistoryAsk) {
    use kriyon_remote::history::{
        history_parts, newest_history, newest_history_parts, pack_history,
    };
    use std::cell::OnceCell;
    // Each packed once, when a device first wants it.
    let whole = OnceCell::new();
    let newest = OnceCell::new();
    let (newest_raw, older) = newest_history(&done.bytes);
    let Some(cols) = served.upgrade().map(|served| (served.size)().0) else {
        return;
    };
    for (device, request, wants_newest) in done.waiters {
        let parts = if wants_newest {
            let packed = newest.get_or_init(|| pack_history(newest_raw));
            newest_history_parts(request, cols, packed.as_deref(), older)
        } else {
            let packed = whole.get_or_init(|| pack_history(&done.bytes));
            history_parts(request, cols, packed.as_deref())
        };
        for part in parts {
            let Ok(frame) = encode(&part) else {
                break;
            };
            let deadline = Instant::now() + HISTORY_PART_WAIT;
            let sent = loop {
                let Some(served) = served.upgrade() else {
                    return;
                };
                // Asked again since: this answer is nothing to it now.
                if served.history_wanted.lock().get(&device) != Some(&request) {
                    break false;
                }
                let mut fanout = served.fanout.lock();
                if !fanout.is_open(&device) {
                    break false;
                }
                if fanout.idle(&device) {
                    let asked = fanout.send(&device, frame.clone()).err().flatten();
                    drop(fanout);
                    served.ask_all(asked.into_iter().collect());
                    served.wake(&[device]);
                    break true;
                }
                drop(fanout);
                drop(served);
                if Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            if !sent {
                break;
            }
        }
    }
}

/// What building a session's [Readable view] entries came to.
#[derive(Debug)]
pub enum EntriesBuilt {
    /// Nothing changed since the build `stamp` names.
    Unchanged,
    /// Not yet: the companion is starting.
    Waiting,
    /// None can be built (exact or off).
    Unavailable(EntriesUnavailable),
    /// Built: every entry, oldest first; `stamp` names this build, for the
    /// next call.
    Built {
        stamp: u64,
        entries: Vec<kriyon_core::readable::Keyed>,
    },
}

/// The packing thread of `served`: snapshots in, queued for their devices.
/// It ends when the session is detached or dropped (its sender goes).
fn packing(served: &std::sync::Weak<Served>, snapshots: std::sync::mpsc::Receiver<SnapshotToPack>) {
    let Ok(mut packer) = Packer::new() else {
        return;
    };
    for snapshot in snapshots {
        let Some(served) = served.upgrade() else {
            return;
        };
        let frames = pack_snapshot(&mut packer, &snapshot);
        let again = served.fanout.lock().snapshot_packed(&snapshot, frames);
        served.ask_all(again.into_iter().collect());
        served.wake_all();
    }
}

impl Served {
    fn ask_all(&self, asks: Vec<RequesterId>) {
        for id in asks {
            (self.ask)(DaemonAsk::Snapshot(id));
        }
    }

    fn wake_all(&self) {
        for wake in self.wakers.lock().values() {
            wake.notify_one();
        }
    }
}

/// Snapshots waiting to be packed, at most, for one session.
const PACKS_WAITING: usize = 4;

/// A device's control stream, as the host writes to it.
struct ControlOut {
    queue: Mutex<ControlQueue>,
    wake: Notify,
    link: Arc<RemoteLink>,
    /// The device takes its screen updates streamed: its `Hello` said a
    /// protocol minor that has them (`kriyon_remote::compress::streams_updates`).
    streamed: bool,
}

impl ControlOut {
    /// Queue `message`; a queue that is full closes the connection: the
    /// device is too slow to keep up even with status.
    fn send(&self, message: &ToDevice) {
        let Ok(frame) = encode(message) else {
            return;
        };
        if self.queue.lock().push(frame).is_err() {
            self.link.close(CloseCode::TooSlow);
        }
        self.wake.notify_one();
    }
}

/// How often a served link's path is looked at.
const PATH_LOOK: Duration = Duration::from_secs(10);

struct Inner {
    host: Arc<dyn ServeHost>,
    sessions: Mutex<HashMap<String, Arc<Served>>>,
    controls: Mutex<HashMap<EndpointId, Arc<ControlOut>>>,
    /// Whether device links ever ran direct (spec §2): a hint that
    /// something blocks direct links when they never do.
    direct: Mutex<kriyon_remote::routes::DirectWatch>,
    heartbeat_seq: AtomicU64,
    /// The session list as devices last heard it, in the host's order;
    /// `None` while no device is connected.
    heard: Mutex<Option<Vec<SessionInfo>>>,
    /// The project list as devices last heard it.
    heard_projects: Mutex<Option<Vec<ProjectInfo>>>,
    /// The plan's use as devices last heard it.
    heard_usage: Mutex<Option<PlanUsage>>,
    /// When the tick last looked at the project list: it changes seldom, and
    /// looking checks every project's folder.
    projects_looked: Mutex<Option<Instant>>,
    /// Refusals answered per device, rate-limited (spec §8).
    refusals: Mutex<kriyon_remote::link_policy::RateLimit<EndpointId>>,
    /// Where this host can be reached now: its addresses and relay, as a
    /// pairing code would say them. Told to every device after its welcome.
    reachable: Mutex<Option<(Vec<String>, Option<String>)>>,
}

/// Serving every paired device's streams. Cheap to clone.
#[derive(Clone)]
pub struct Serve(Arc<Inner>);

/// A remote start a device asked for, past its check. Never a worktree:
/// worktree setup runs scripts, so a remote start doesn't ask for one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteStart {
    /// The device's id for this start, so a resend returns the same session.
    pub request_id: kriyon_remote::message::RequestId,
    pub project_id: String,
    pub title: Option<String>,
}

/// The facts one message is checked against, owned, so no lock is held
/// across the check.
struct Facts {
    device: EndpointId,
    role: Option<Role>,
    live: Option<(String, LiveSession)>,
    /// The folder of the project a `StartSession` names.
    folder: Option<(String, ProjectFolder)>,
}

impl HostFacts for Facts {
    fn role(&self, device: &EndpointId) -> Option<Role> {
        self.role.filter(|_| *device == self.device)
    }

    fn session(&self, id: &str) -> Option<SessionView<'_>> {
        let (live_id, live) = self.live.as_ref()?;
        (live_id == id).then_some(SessionView {
            run: live.run,
            control: &live.control,
            dialog: live.dialog,
            // Checked where it counts, at the write, under the gate's lock:
            // the box may fill or empty while the message waits to go.
            input_typed: false,
            cols: live.size.0,
            rows: live.size.1,
        })
    }

    fn project_folder(&self, project_id: &str) -> ProjectFolder {
        self.folder
            .as_ref()
            .filter(|(id, _)| id == project_id)
            .map_or(ProjectFolder::NoSuchProject, |(_, folder)| *folder)
    }

    fn min_protocol_minor(&self) -> u16 {
        MIN_PROTOCOL_MINOR
    }
}

/// The session a message names, for the facts it is checked against.
fn named_session<'a>(stream: Option<&'a str>, message: &'a Decoded<FromDevice>) -> Option<&'a str> {
    match message {
        Decoded::Message(
            FromDevice::Open { session_id, .. } | FromDevice::TakeControl { session_id },
        ) => Some(session_id),
        _ => stream,
    }
}

impl Serve {
    #[must_use]
    pub fn new(host: Arc<dyn ServeHost>) -> Self {
        Self(Arc::new(Inner {
            host,
            sessions: Mutex::new(HashMap::new()),
            controls: Mutex::new(HashMap::new()),
            direct: Mutex::default(),
            heartbeat_seq: AtomicU64::new(0),
            heard: Mutex::new(None),
            heard_projects: Mutex::new(None),
            heard_usage: Mutex::new(None),
            projects_looked: Mutex::new(None),
            reachable: Mutex::new(None),
            refusals: Mutex::new(kriyon_remote::link_policy::RateLimit::new(
                kriyon_remote::link_policy::REFUSALS_PER_WINDOW,
                kriyon_remote::link_policy::REFUSAL_WINDOW,
            )),
        }))
    }

    /// Serve session `id`: `ask` asks its daemon for a snapshot for a
    /// requester (and must not wait: it is called from the daemon reader),
    /// `size` is its screen size now. Once per session: again keeps what is
    /// served.
    pub fn attach(
        &self,
        id: &str,
        ask: impl Fn(DaemonAsk) + Send + Sync + 'static,
        size: impl Fn() -> (u16, u16) + Send + Sync + 'static,
    ) {
        let mut sessions = self.0.sessions.lock();
        // A session started again (a reattach) keeps its devices' streams.
        if sessions.contains_key(id) {
            return;
        }
        let Ok(fanout) = SessionFanout::new(SESSION_QUEUE_LIMIT) else {
            return;
        };
        let served = Arc::new(Served {
            fanout: Mutex::new(fanout),
            ask: Box::new(ask),
            size: Box::new(size),
            wakers: Mutex::new(HashMap::new()),
            ended: std::sync::atomic::AtomicBool::new(false),
            packs: Mutex::new(None),
            readers: Mutex::default(),
            book: Mutex::default(),
            parked: Mutex::default(),
            reading: std::sync::atomic::AtomicBool::new(false),
            history: Mutex::new(None),
            history_wanted: Mutex::default(),
            next_history: std::sync::atomic::AtomicU32::new(1),
            opens: Mutex::default(),
        });
        // A few waiting at most: one that finds it full is dropped, and its
        // device asks again (its screen re-asks on a timer).
        let (packs, snapshots) = std::sync::mpsc::sync_channel(PACKS_WAITING);
        let weak = Arc::downgrade(&served);
        if std::thread::Builder::new()
            .name("kriyon-remote-pack".into())
            .spawn(move || packing(&weak, snapshots))
            .is_ok()
        {
            *served.packs.lock() = Some(packs);
        }
        sessions.insert(id.to_string(), served);
    }

    /// Stop serving session `id`: it closed. Its device streams end.
    pub fn detach(&self, id: &str) {
        let served = self.0.sessions.lock().remove(id);
        if let Some(served) = served {
            served.ended.store(true, Ordering::Relaxed);
            served.packs.lock().take();
            served.wake_all();
        }
    }

    /// Every session a remote device has open: [Onlooker]s for auto-sleep,
    /// and woken like the desktop's focused session.
    #[must_use]
    pub fn onlooked_sessions(&self) -> Vec<String> {
        let sessions: Vec<(String, Arc<Served>)> = self
            .0
            .sessions
            .lock()
            .iter()
            .map(|(id, served)| (id.clone(), Arc::clone(served)))
            .collect();
        sessions
            .into_iter()
            .filter(|(_, served)| served.fanout.lock().open_count() > 0)
            .map(|(id, _)| id)
            .collect()
    }

    /// Whether direct links look blocked: devices have reached this host only
    /// through the relay for a while ([`kriyon_remote::routes::DirectWatch`]).
    #[must_use]
    pub fn direct_links_blocked(&self) -> bool {
        self.0.direct.lock().blocked(Instant::now())
    }

    /// Start the direct-link watch over: remote access came on again.
    pub fn watch_direct_links_again(&self) {
        *self.0.direct.lock() = kriyon_remote::routes::DirectWatch::default();
    }

    /// Whether any device is connected now: it sees what needs you for
    /// itself, so no phone needs waking.
    #[must_use]
    pub fn has_devices(&self) -> bool {
        !self.0.controls.lock().is_empty()
    }

    /// Whether `device` has session `id` open now.
    #[must_use]
    pub fn has_open(&self, id: &str, device: &EndpointId) -> bool {
        self.served(id)
            .is_some_and(|served| served.fanout.lock().is_open(device))
    }

    /// Whether `device` has a connection served now.
    fn has_control(&self, device: &EndpointId) -> bool {
        self.0.controls.lock().contains_key(device)
    }

    /// Whether a remote device has session `id` open.
    #[must_use]
    pub fn is_onlooked(&self, id: &str) -> bool {
        self.served(id)
            .is_some_and(|served| served.fanout.lock().open_count() > 0)
    }

    fn served(&self, id: &str) -> Option<Arc<Served>> {
        self.0.sessions.lock().get(id).cloned()
    }

    /// Where this host can be reached now (`ip:port` addresses, its relay):
    /// every device welcomed from now on hears it (ADR-0065).
    pub fn set_reachable(&self, addrs: Vec<String>, relay_url: Option<String>) {
        *self.0.reachable.lock() = Some((addrs, relay_url));
    }

    /// Session `id`'s terminal took a new size from the host's window: every
    /// device with it open gets a fresh snapshot at that size. Call it after
    /// the resize reached the daemon, and not under the session's gate lock.
    pub fn resized(&self, id: &str) {
        let Some(served) = self.served(id) else {
            return;
        };
        let asks = served.fanout.lock().resized();
        served.ask_all(asks);
        served.wake_all();
    }

    /// One event from session `id`'s daemon, in order. Called from its
    /// reader thread: never waits.
    #[must_use]
    pub fn on_event(&self, id: &str, event: DaemonEvent<'_>) -> EventNote {
        let Some(served) = self.served(id) else {
            return EventNote::default();
        };
        let mut note = EventNote::default();
        // Asked before the fan-out lock: it takes the session's gate lock.
        let size = matches!(event, DaemonEvent::SnapshotEnd { .. }).then(|| (served.size)());
        let asks = {
            let mut fanout = served.fanout.lock();
            match event {
                DaemonEvent::Hello { run } => {
                    note.run = Some(run);
                    fanout.hello(run)
                }
                DaemonEvent::Output(bytes) => fanout.output(bytes),
                DaemonEvent::Screen(_) => fanout.screen(),
                DaemonEvent::Dialog(state) => {
                    let mut asks = Vec::new();
                    note.dialog = fanout
                        .dialog(state.generation, &mut asks)
                        .map(|at| (state, at));
                    asks
                }
                DaemonEvent::Snapshot { id, bytes } => {
                    fanout.snapshot_part(id, bytes);
                    Vec::new()
                }
                DaemonEvent::SnapshotEnd { id } => {
                    // Compressing a big screen takes a while: never on the
                    // daemon's reader, never under this lock.
                    let mut asks = Vec::new();
                    let snapshot = fanout.snapshot_end(
                        id,
                        size.unwrap_or(kriyon_remote::writer::DEFAULT_SCREEN),
                        &mut asks,
                    );
                    let unsent = snapshot.and_then(|snapshot| match served.packs.lock().as_ref() {
                        // Too many waiting, or no packing thread: it counts
                        // as not packed, its held updates go, and it is asked
                        // for again (through the device's gate).
                        Some(packs) => match packs.try_send(snapshot) {
                            Ok(()) => None,
                            Err(
                                std::sync::mpsc::TrySendError::Full(snapshot)
                                | std::sync::mpsc::TrySendError::Disconnected(snapshot),
                            ) => Some(snapshot),
                        },
                        None => Some(snapshot),
                    });
                    // Not packed: asked for again, through the gate.
                    asks.extend(
                        unsent.and_then(|snapshot| fanout.snapshot_packed(&snapshot, None)),
                    );
                    asks
                }
                DaemonEvent::History { id, bytes } => {
                    served.history_part(id, bytes);
                    Vec::new()
                }
                DaemonEvent::HistoryEnd { id } => {
                    served.history_end(id);
                    Vec::new()
                }
                DaemonEvent::InputBox { typed } => {
                    note.input_box = Some(typed);
                    Vec::new()
                }
                DaemonEvent::Busy(_) => Vec::new(),
            }
        };
        served.ask_all(asks);
        served.wake_all();
        note
    }

    /// Send every device a heartbeat: called from the app's main loop, so it
    /// proves the app is alive, not just the socket.
    pub fn heartbeat(&self, at_ms: u64) {
        let seq = self.0.heartbeat_seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.broadcast(&ToDevice::Heartbeat { seq, at: at_ms });
    }

    /// Tell every device about sessions whose entry changed since they last
    /// heard; a session that went away sends the whole list.
    pub fn sessions_changed(&self) {
        // Nobody to tell: no list built. The next device starts from Welcome.
        if self.0.controls.lock().is_empty() {
            *self.0.heard.lock() = None;
            *self.0.heard_projects.lock() = None;
            *self.0.heard_usage.lock() = None;
            return;
        }
        let due = {
            let mut looked = self.0.projects_looked.lock();
            let due = looked.is_none_or(|at| at.elapsed() >= PROJECTS_EVERY);
            if due {
                *looked = Some(Instant::now());
            }
            due
        };
        if due {
            self.projects_changed();
        }
        let usage = self.0.host.usage();
        let usage_changed = self.0.heard_usage.lock().replace(usage) != Some(usage);
        if usage_changed {
            self.broadcast(&ToDevice::Usage { usage });
        }
        let now = self.0.host.sessions();
        let mut guard = self.0.heard.lock();
        let heard = guard.get_or_insert_with(Vec::new);
        // Devices keep the host's order: a status changes a session in
        // place or adds it at the end, so anything else is the whole list.
        let in_place =
            heard.len() <= now.len() && heard.iter().zip(&now).all(|(was, is)| was.id == is.id);
        let changed: Vec<SessionInfo> = now
            .iter()
            .enumerate()
            .filter(|(at, info)| heard.get(*at) != Some(*info))
            .map(|(_, info)| info.clone())
            .collect();
        *heard = now;
        let list = (!in_place).then(|| heard.clone());
        drop(guard);
        if let Some(sessions) = list {
            self.broadcast(&ToDevice::SessionList { sessions });
        } else {
            for session in changed {
                self.broadcast(&ToDevice::SessionStatus { session });
            }
        }
    }

    /// Tell every device the project list if it changed since they heard it.
    /// The tick looks every [`PROJECTS_EVERY`]; call it at once when a
    /// project, or the approved roots, changed. Blocking: not on the runtime.
    pub fn projects_changed(&self) {
        let now = self.0.host.projects();
        let mut heard = self.0.heard_projects.lock();
        if heard.as_ref() == Some(&now) {
            return;
        }
        *heard = Some(now.clone());
        drop(heard);
        self.broadcast(&ToDevice::ProjectList { projects: now });
    }

    /// Every device hears who holds [Typing control] of session `id` now.
    pub fn broadcast_control(&self, id: &str, change: Change) {
        self.broadcast(&ToDevice::Control {
            session_id: id.to_string(),
            holder: change.holder,
            epoch: change.epoch,
        });
    }

    fn broadcast(&self, message: &ToDevice) {
        let controls: Vec<Arc<ControlOut>> = self.0.controls.lock().values().cloned().collect();
        for control in controls {
            control.send(message);
        }
    }

    /// Whether to answer refusing `device` for `reason` on `stream`: logged
    /// (the reason, the stream and the device's short id, never the
    /// payload), and at most `REFUSALS_PER_WINDOW` logged and answered per
    /// `REFUSAL_WINDOW` (spec §8). The log says once when a device goes
    /// over, not for every refusal after. Always answered past the limit:
    /// a refused write (`answers_write`: the device waits on its answer as
    /// it would on an `InputAck`) and `NotPaired`, which a removed device
    /// must hear.
    fn refusal(
        &self,
        device: &EndpointId,
        reason: RefuseReason,
        stream: &'static str,
        answers_write: bool,
    ) -> bool {
        let always = answers_write || reason == RefuseReason::NotPaired;
        let counted = self.0.refusals.lock().count(device, Instant::now());
        if counted == Counted::Over {
            return always;
        }
        self.0.host.audit(AuditEvent::Refused {
            device: *device,
            reason,
            stream,
        });
        if counted == Counted::Last {
            self.0
                .host
                .audit(AuditEvent::RefusedTooOften { device: *device });
        }
        true
    }

    /// Run `call` on the app, off the async runtime: any [`ServeHost`] call
    /// may wait (the store, a session's gate, its daemon's socket), and a
    /// connection's tasks must never hold a runtime thread while it does.
    /// `None` only if the blocking pool failed.
    async fn blocking<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn ServeHost) -> T + Send + 'static,
    ) -> Option<T> {
        let host = Arc::clone(&self.0.host);
        tokio::task::spawn_blocking(move || call(host.as_ref()))
            .await
            .ok()
    }

    /// The facts a message from `device` is checked against. Its role is the
    /// one it connected with, never more than the person has left it since;
    /// it counts as paired while its control stream is served, which ends
    /// when removal closes its connection (`hello`: the stream that is being
    /// opened).
    async fn facts(
        &self,
        device: EndpointId,
        role: Role,
        session: Option<&str>,
        hello: bool,
    ) -> Facts {
        let paired = hello || self.0.controls.lock().contains_key(&device);
        let session = session.map(str::to_string);
        let (role, live) = self
            .blocking(move |host| {
                let role = paired
                    .then_some(role)
                    .and_then(|role| host.role_now(&device, role));
                let live = session.and_then(|id| {
                    let live = host.session(&id)?;
                    Some((id, live))
                });
                (role, live)
            })
            .await
            .unwrap_or((None, None));
        Facts {
            device,
            role,
            live,
            folder: None,
        }
    }

    /// Serve one paired device's connection until it closes. Its role is the
    /// one it connected with: a role change or removal closes the connection.
    pub async fn serve(self, link: Arc<RemoteLink>) {
        let device = link.device();
        let role = link.role();
        let Ok((writer, reader)) = link.accept_stream().await else {
            return;
        };
        let Some((out, tasks)) = self.welcome(&link, device, role, writer, reader).await else {
            return;
        };
        // Which path the link runs over, now and then: a direct one can form
        // after the link starts on the relay.
        let mut look = tokio::time::interval(PATH_LOOK);
        loop {
            tokio::select! {
                stream = link.accept_stream() => match stream {
                    Ok((writer, reader)) => {
                        tokio::spawn(self.clone().serve_session(device, role, writer, reader));
                    }
                    Err(_) => break,
                },
                _ = look.tick() => {
                    if let Some(path) = link.path() {
                        self.0.direct.lock().note(path, Instant::now());
                    }
                }
                () = link.closed() => break,
            }
        }
        for task in tasks {
            task.abort();
        }
        // Only this connection's entry: the device may have reconnected.
        let ours = {
            let mut controls = self.0.controls.lock();
            let ours = controls
                .get(&device)
                .is_some_and(|held| Arc::ptr_eq(held, &out));
            if ours {
                controls.remove(&device);
            }
            ours
        };
        // Whatever it held goes back to the host (spec §5): input it buffered
        // before the drop can never land. Not if it is already back on a new
        // connection.
        if ours {
            let serve = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                // Not if it is back already: a release now would take away
                // control its new connection took.
                if !serve.has_control(&device) {
                    serve.0.host.release(&device);
                }
            })
            .await;
        }
    }

    /// Read the control stream's `Hello` and answer it: `Welcome`, or a
    /// refusal (and, for an app too old, a close). Then serve the stream.
    async fn welcome(
        &self,
        link: &Arc<RemoteLink>,
        device: EndpointId,
        role: Role,
        mut writer: MessageWriter<ToDevice>,
        mut reader: MessageReader<FromDevice>,
    ) -> Option<(Arc<ControlOut>, [tokio::task::JoinHandle<()>; 2])> {
        let first = reader.next().await.ok()??;
        let streamed = matches!(
            first,
            Decoded::Message(FromDevice::Hello { protocol_minor, .. })
                if kriyon_remote::compress::streams_updates(protocol_minor)
        );
        let verdict = authorize(
            &device,
            Stream::Control,
            &first,
            &self.facts(device, role, None, true).await,
        )
        .and(match first {
            Decoded::Message(FromDevice::Hello { .. }) => Ok(()),
            _ => Err(RefuseReason::NotAllowed),
        });
        if let Err(reason) = verdict {
            let _ = writer.send(&ToDevice::Refused { reason }).await;
            writer.finish();
            if matches!(reason, RefuseReason::TooOld { .. }) {
                link.close(CloseCode::TooOld);
            }
            return None;
        }
        let (sessions, host_name, projects, usage) = self
            .blocking(|host| {
                (
                    host.sessions(),
                    host.host_name(),
                    host.projects(),
                    host.usage(),
                )
            })
            .await?;
        writer
            .send(&ToDevice::Welcome {
                host_name,
                protocol_minor: PROTOCOL_MINOR,
                role,
                sessions: sessions.clone(),
            })
            .await
            .ok()?;
        // Then where a session can be started, and the plan's use: Viewers
        // hear them too.
        writer
            .send(&ToDevice::ProjectList {
                projects: projects.clone(),
            })
            .await
            .ok()?;
        writer.send(&ToDevice::Usage { usage }).await.ok()?;
        // Where it is now, for the device's next dial (ADR-0065).
        let reachable = self.0.reachable.lock().clone();
        if let Some((addrs, relay_url)) = reachable {
            writer
                .send(&ToDevice::Reachable { addrs, relay_url })
                .await
                .ok()?;
        }
        let out = Arc::new(ControlOut {
            queue: Mutex::new(ControlQueue::new(CONTROL_QUEUE_LIMIT)),
            wake: Notify::new(),
            link: Arc::clone(link),
            streamed,
        });
        let replaced = self.0.controls.lock().insert(device, Arc::clone(&out));
        // A device that dialed again before the host saw its old connection
        // end gives back what it held now (spec §5): the old connection's
        // end won't, since it is no longer the device's entry.
        if let Some(old) = replaced {
            // Its old connection is dead (the app was killed and opened again
            // within QUIC's idle timeout) or a duplicate: it goes now, and its
            // session streams with it, so the new ones open at once.
            old.link.close(CloseCode::HostClosing);
            self.drop_streams_of(&device);
            let host = Arc::clone(&self.0.host);
            let _ = tokio::task::spawn_blocking(move || host.release(&device)).await;
        }
        self.catch_up(&out, sessions, projects, usage);
        let writing = tokio::spawn(write_control(writer, Arc::clone(&out)));
        let serve = self.clone();
        let reading_out = Arc::clone(&out);
        let reading = tokio::spawn(async move {
            serve.read_control(device, role, reader, reading_out).await;
        });
        Some((out, [writing, reading]))
    }

    /// A device just welcomed with `sessions`, `projects` and `usage`, as
    /// read then, hears what the other devices heard since (a tick while it
    /// was being welcomed), so the changes after reach it as they reach the
    /// others. A first device's lists become what devices heard.
    fn catch_up(
        &self,
        out: &ControlOut,
        sessions: Vec<SessionInfo>,
        projects: Vec<ProjectInfo>,
        usage: PlanUsage,
    ) {
        if let Some(sessions) = heard_since(&self.0.heard, sessions) {
            out.send(&ToDevice::SessionList { sessions });
        }
        if let Some(projects) = heard_since(&self.0.heard_projects, projects) {
            out.send(&ToDevice::ProjectList { projects });
        }
        if let Some(usage) = heard_since(&self.0.heard_usage, usage) {
            out.send(&ToDevice::Usage { usage });
        }
    }

    /// Answer what a device sends on its control stream.
    async fn read_control(
        &self,
        device: EndpointId,
        role: Role,
        mut reader: MessageReader<FromDevice>,
        out: Arc<ControlOut>,
    ) {
        while let Ok(Some(message)) = reader.next().await {
            if let Decoded::Message(FromDevice::StartSession { request_id, .. }) = &message {
                let request_id = *request_id;
                // On its own task: it reads the store, and a shell takes a
                // moment to open; the control stream keeps being read.
                tokio::spawn(self.clone().start(
                    device,
                    role,
                    message,
                    request_id,
                    Arc::clone(&out),
                ));
                continue;
            }
            if let Decoded::Message(
                FromDevice::ListFolders { request, .. } | FromDevice::AddProject { request, .. },
            ) = &message
            {
                let request = *request;
                // On its own task: it reads the disk.
                tokio::spawn(self.clone().folders(
                    device,
                    role,
                    message,
                    request,
                    Arc::clone(&out),
                ));
                continue;
            }
            let facts = self
                .facts(device, role, named_session(None, &message), false)
                .await;
            let checked = authorize(&device, Stream::Control, &message, &facts);
            let verdict = match (checked, message) {
                (Err(reason), _) => Err(reason),
                (Ok(()), Decoded::Message(FromDevice::PushToken { key_id, sealed })) => {
                    self.blocking(move |host| host.set_push_token(&device, key_id, sealed))
                        .await;
                    Ok(())
                }
                (Ok(()), Decoded::Message(FromDevice::ForgetPushToken)) => {
                    self.blocking(move |host| host.forget_push_token(&device))
                        .await;
                    Ok(())
                }
                (Ok(()), Decoded::Message(FromDevice::RelaySignInAsk { user_code })) => {
                    self.ask_sign_in(device, user_code, Arc::clone(&out)).await;
                    Ok(())
                }
                (Ok(()), Decoded::Message(FromDevice::ReleaseControl { session_id })) => {
                    self.blocking(move |host| host.give_back(&session_id, &device))
                        .await;
                    Ok(())
                }
                (Ok(()), _) => Ok(()),
            };
            if let Err(reason) = verdict {
                if self.refusal(&device, reason, "control", false) {
                    out.send(&ToDevice::Refused { reason });
                }
            }
        }
    }

    /// Hand a [Shared sign-in] ask to the app, and answer it on `out` once
    /// the person did (ADR-0067). The person may take minutes: the control
    /// stream goes on meanwhile.
    async fn ask_sign_in(&self, device: EndpointId, user_code: String, out: Arc<ControlOut>) {
        let (reply, answered) = tokio::sync::oneshot::channel();
        self.0.host.audit(AuditEvent::SharedSignInAsked { device });
        self.blocking(move |host| host.relay_sign_in_ask(&device, user_code, reply))
            .await;
        let host = Arc::clone(&self.0.host);
        tokio::spawn(async move {
            let answer = match tokio::time::timeout(SIGN_IN_ASK_WAIT, answered).await {
                Ok(Ok(answer)) => answer,
                _ => SignInAnswer::Declined,
            };
            let end = match answer {
                SignInAnswer::Approved => SignInEnd::Approved,
                SignInAnswer::Declined => SignInEnd::Declined,
                SignInAnswer::HostSignedOut | SignInAnswer::Failed | SignInAnswer::Unknown => {
                    SignInEnd::Failed
                }
            };
            host.audit(AuditEvent::SharedSignIn { device, end });
            out.send(&ToDevice::RelaySignInAnswer { answer });
        });
    }

    /// Answer one `StartSession`: the session this request already made (a
    /// resend), else the check, then the start. Every answer names the
    /// request: `StartResult`, or `StartRefused`.
    async fn start(
        self,
        device: EndpointId,
        role: Role,
        message: Decoded<FromDevice>,
        request_id: kriyon_remote::message::RequestId,
        out: Arc<ControlOut>,
    ) {
        let Decoded::Message(FromDevice::StartSession {
            project_id,
            title,
            worktree,
            ..
        }) = &message
        else {
            return;
        };
        let asked = (project_id.clone(), *worktree);
        let looked = self
            .blocking(move |host| {
                let (project_id, worktree) = asked;
                // Asked only of a Controller: what it already started is its own.
                let made = (role == Role::Controller)
                    .then(|| host.started(&device, &request_id))
                    .flatten();
                // Looked up only where the check gets that far.
                let folder = (made.is_none() && role == Role::Controller && !worktree)
                    .then(|| (project_id.clone(), host.project_folder(&project_id)));
                (made, folder)
            })
            .await;
        let Some((made, folder)) = looked else {
            return;
        };
        let refused = |reason| ToDevice::StartRefused { request_id, reason };
        if let Some(made) = made {
            // A resend: the same answer the first one got.
            out.send(&match made {
                Ok(session_id) => ToDevice::StartResult {
                    request_id,
                    session_id,
                },
                Err(reason) => refused(reason),
            });
            return;
        }
        let mut facts = self.facts(device, role, None, false).await;
        facts.folder = folder;
        if let Err(reason) = authorize(&device, Stream::Control, &message, &facts) {
            // Recorded up to the limit; always answered, as its request waits.
            self.refusal(&device, reason, "control", true);
            out.send(&refused(reason));
            return;
        }
        let started = self
            .0
            .host
            .start_session(
                device,
                RemoteStart {
                    request_id,
                    project_id: project_id.clone(),
                    title: title.clone(),
                },
            )
            .await;
        if let Ok(session) = &started {
            self.0.host.audit(AuditEvent::SessionStarted {
                device,
                session: session.clone(),
            });
        }
        out.send(&match started {
            Ok(session_id) => ToDevice::StartResult {
                request_id,
                session_id,
            },
            Err(reason) => refused(reason),
        });
    }

    /// Answer one [Folder browsing] request, named by its `request`: the
    /// check, then the listing (`Folders`) or the add (`ProjectAdded`, after
    /// every device heard the new project list), or `FolderRefused`.
    async fn folders(
        self,
        device: EndpointId,
        role: Role,
        message: Decoded<FromDevice>,
        request: u32,
        out: Arc<ControlOut>,
    ) {
        let refused = |reason| ToDevice::FolderRefused { request, reason };
        let facts = self.facts(device, role, None, false).await;
        if let Err(reason) = authorize(&device, Stream::Control, &message, &facts) {
            // Recorded up to the limit; always answered, as its request waits.
            self.refusal(&device, reason, "control", true);
            out.send(&refused(reason));
            return;
        }
        let Decoded::Message(message) = message else {
            return;
        };
        let serve = self.clone();
        let answer = self
            .blocking(move |host| match message {
                FromDevice::ListFolders { path, .. } => {
                    let listing = host.list_folders(path.as_deref())?;
                    Ok(ToDevice::Folders {
                        request,
                        path: listing.path,
                        folders: listing.folders,
                        more: listing.more,
                    })
                }
                FromDevice::AddProject {
                    path, new_folder, ..
                } => {
                    let project_id = host.add_project(&path, new_folder.as_deref())?;
                    host.audit(AuditEvent::ProjectAdded { device });
                    // Told first, so the device can start a session in it
                    // as soon as it hears the answer.
                    serve.projects_changed();
                    Ok(ToDevice::ProjectAdded {
                        request,
                        project_id,
                    })
                }
                _ => Err(RefuseReason::NotAllowed),
            })
            .await
            .unwrap_or(Err(RefuseReason::FolderNotAllowed));
        out.send(&answer.unwrap_or_else(refused));
    }

    /// The first message on a session stream, `Open`, checked: the session
    /// served, its id, and the device's waker; `None` once refused (the
    /// refusal sent, the stream finished).
    async fn open_stream(
        &self,
        device: EndpointId,
        role: Role,
        first: &Decoded<FromDevice>,
        writer: &mut MessageWriter<ToDevice>,
    ) -> Option<(Arc<Served>, String, Arc<Notify>)> {
        let opened = authorize(
            &device,
            Stream::Unopened,
            first,
            &self
                .facts(device, role, named_session(None, first), false)
                .await,
        )
        .and_then(|()| match first {
            Decoded::Message(FromDevice::Open { session_id, screen }) => {
                Ok((session_id.clone(), *screen))
            }
            _ => Err(RefuseReason::NotAllowed),
        })
        .and_then(|(id, screen)| {
            Ok((
                self.served(&id).ok_or(RefuseReason::NoSuchSession)?,
                id,
                screen,
            ))
        });
        let (served, id, screen) = match opened {
            Ok(opened) => opened,
            Err(reason) => {
                self.refusal(&device, reason, "open", false);
                let _ = writer.send(&ToDevice::Refused { reason }).await;
                writer.finish();
                return None;
            }
        };
        if !served.open_turn(device, screen).await {
            // The device opened the session again while this open waited
            // (on a new link, say): that stream is its one.
            let _ = writer
                .send(&ToDevice::Refused {
                    reason: RefuseReason::NotAllowed,
                })
                .await;
            writer.finish();
            return None;
        }
        // Once per device: two streams would share, and split, one queue. A
        // device opening it again (its app restarted, or the host missed a
        // stream's end) gets the new stream; the old one ends.
        if served.fanout.lock().is_open(&device) {
            let old = served.wakers.lock().remove(&device);
            self.drop_stream(&served, &id, &device);
            if let Some(old) = old {
                old.notify_one();
            }
        }
        let wake = Arc::new(Notify::new());
        let streamed = self
            .0
            .controls
            .lock()
            .get(&device)
            .is_some_and(|out| out.streamed);
        let opened = {
            let mut fanout = served.fanout.lock();
            (!fanout.is_open(&device)).then(|| {
                let ask = if screen {
                    fanout.open(device, streamed)
                } else {
                    // Its entries only: no screen until it turns it on.
                    fanout.open_without_screen(device, streamed);
                    None
                };
                (ask, fanout.open_count())
            })
        };
        let Some((ask, open)) = opened else {
            // Opened again on another stream meanwhile: this one is the older.
            self.refusal(&device, RefuseReason::NotAllowed, "open", false);
            let _ = writer
                .send(&ToDevice::Refused {
                    reason: RefuseReason::NotAllowed,
                })
                .await;
            writer.finish();
            return None;
        };
        served.wakers.lock().insert(device, Arc::clone(&wake));
        if open == 1 {
            let looked_at = id.clone();
            self.blocking(move |host| host.set_onlooked(&looked_at, true))
                .await;
        }
        // An older daemon can't make a snapshot for one device: nothing to
        // show it but a refusal.
        match ask {
            Some(ask) => (served.ask)(DaemonAsk::Snapshot(ask)),
            None if screen => {
                self.close_session(&served, &id, &device, &wake);
                let _ = writer
                    .send(&ToDevice::Refused {
                        reason: RefuseReason::NotAllowed,
                    })
                    .await;
                writer.finish();
                return None;
            }
            None => {}
        }
        Some((served, id, wake))
    }

    /// Serve one session stream: its `Open`, then the session's screen, until
    /// the device closes it or the session ends.
    async fn serve_session(
        self,
        device: EndpointId,
        role: Role,
        mut writer: MessageWriter<ToDevice>,
        mut reader: MessageReader<FromDevice>,
    ) {
        let Ok(Some(first)) = reader.next().await else {
            return;
        };
        let Some((served, id, wake)) = self.open_stream(device, role, &first, &mut writer).await
        else {
            return;
        };
        let (answers, answered) = tokio::sync::mpsc::channel::<ToDevice>(8);
        let writing = tokio::spawn(write_session(
            writer,
            Arc::clone(&served),
            device,
            Arc::clone(&wake),
            answered,
        ));
        let mut history_asks = HistoryAsks::new(Arc::clone(&served), device);
        while let Ok(Some(message)) = reader.next().await {
            // What it says it drew, held to what it was sent.
            let message = held_to_sent(message, served.fanout.lock().sent_seq(&device));
            let facts = self.facts(device, role, Some(&id), false).await;
            let checked = authorize(&device, Stream::Session(&id), &message, &facts);
            let answers_write = is_write(&message);
            let answer = match (checked, message) {
                (Err(reason), message) => Some(refused(&message, reason)),
                (Ok(()), Decoded::Message(FromDevice::RequestHistory { request })) => {
                    history_asks.take_up(request, false);
                    None
                }
                (Ok(()), Decoded::Message(FromDevice::RequestNewestHistory { request })) => {
                    history_asks.take_up(request, true);
                    None
                }
                (Ok(()), Decoded::Message(message)) => {
                    if self.stream_request(&served, &id, device, &message) {
                        None
                    } else {
                        self.write(&id, device, role, &message).await
                    }
                }
                (Ok(()), Decoded::Unknown { .. }) => Some(ToDevice::Refused {
                    reason: RefuseReason::UnknownMessage,
                }),
            };
            if let Some(answer) = answer {
                self.answer_on_session(&device, answer, answers_write, &answers, &wake)
                    .await;
            }
        }
        writing.abort();
        self.close_session(&served, &id, &device, &wake);
    }

    /// Send `answer` on a session stream: a refusal only within its rate
    /// ([`Self::refusal`]). The answer to a write always goes, waiting for
    /// room (the device waits on it); other answers past a handful waiting
    /// are dropped, not queued.
    async fn answer_on_session(
        &self,
        device: &EndpointId,
        answer: ToDevice,
        answers_write: bool,
        answers: &tokio::sync::mpsc::Sender<ToDevice>,
        wake: &Notify,
    ) {
        if let ToDevice::Refused { reason } | ToDevice::WriteRefused { reason, .. } = &answer {
            if !self.refusal(device, *reason, "session", answers_write) {
                return;
            }
        }
        if answers_write {
            wake.notify_one();
            let _ = answers.send(answer).await;
        } else {
            let _ = answers.try_send(answer);
        }
        wake.notify_one();
    }

    /// A device's typing, compose or resize, past `authorize`: through the
    /// session's writer, which checks again atomically with the write. The
    /// answer: an `InputAck` (the bytes reached the PTY, or not) or a refusal.
    async fn write(
        &self,
        id: &str,
        device: EndpointId,
        role: Role,
        message: &FromDevice,
    ) -> Option<ToDevice> {
        let (Some(write), Some(write_id)) = (PendingWrite::of(message), write_id_of(message))
        else {
            return Some(ToDevice::Refused {
                reason: RefuseReason::NotAllowed,
            });
        };
        // The writer's lock and the PTY write can wait: off the async runtime.
        let call = |write: PendingWrite, bytes: Vec<u8>, size: Option<(u16, u16)>| {
            let id = id.to_string();
            async move {
                self.blocking(move |host| match size {
                    Some(size) => host.device_resize(&id, &device, role, &write, size),
                    None => host.device_input(&id, &device, role, &write, &bytes),
                })
                .await
                .unwrap_or(Err(RefuseReason::NotAllowed))
            }
        };
        let outcome = match message {
            FromDevice::Input { bytes, .. } => call(write, bytes.clone(), None).await,
            FromDevice::Compose { text, .. } => {
                // The same keys the desktop's composer sends, with its waits.
                // A key that didn't reach the PTY ends it: what follows (the
                // Enter) must not go in without it. A compose cut off partway
                // leaves the keys before the cut typed. Only its first key
                // waits for an empty input box: the rest follow it into the
                // box it fills.
                let mut written = true;
                let mut this_key = write;
                for key in kriyon_core::attachment::keystrokes(text, &[]) {
                    let sent = call(this_key, key.text.into_bytes(), None).await;
                    this_key = write.rest_of_message();
                    match sent {
                        Ok(true) => {}
                        Ok(false) => {
                            written = false;
                            break;
                        }
                        Err(reason) => return Some(ToDevice::WriteRefused { write_id, reason }),
                    }
                    if key.wait_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(key.wait_ms)).await;
                    }
                }
                Ok(written)
            }
            // Acked like typing: whether the PTY took the size.
            FromDevice::Resize { cols, rows, .. } => {
                call(write, Vec::new(), Some((*cols, *rows))).await
            }
            _ => Err(RefuseReason::NotAllowed),
        };
        Some(match outcome {
            Ok(written) => ToDevice::InputAck {
                epoch: write.epoch,
                written,
                write_id,
            },
            Err(reason) => ToDevice::WriteRefused { write_id, reason },
        })
    }

    /// A device's `Resync` (a fresh snapshot), `Screen` (turn its screen on
    /// or off), `RequestEntries` (start reading entries) or `StopEntries` on
    /// session `id`'s stream, done; `false` for any other message (a write).
    fn stream_request(
        &self,
        served: &Arc<Served>,
        id: &str,
        device: EndpointId,
        request: &FromDevice,
    ) -> bool {
        match request {
            FromDevice::RequestEntries { since } => {
                let mut readers = served.readers.lock();
                let parked = served.parked.lock().remove(&device);
                let reader = parked
                    .and_then(|(reader, live)| reader.resume(*since, live))
                    .unwrap_or_default();
                readers.insert(device, reader);
                drop(readers);
                if !self.start_reading(served, id) {
                    // Its thread runs, its book up to date as of its last
                    // tick: this reader gets the book now, not at the next
                    // tick (the others have it all, so get nothing).
                    served.send_entries();
                }
            }
            FromDevice::OlderEntries {
                request,
                below,
                cursor,
            } => served.send_older(device, *request, *below, cursor),
            FromDevice::StopEntries => {
                // Its entries thread ends once nobody reads; its reader is
                // kept for when it reads again on this stream.
                let mut readers = served.readers.lock();
                if let Some(reader) = readers.remove(&device) {
                    served.parked.lock().insert(device, (reader, true));
                }
            }
            FromDevice::Resync => {
                let ask = served.fanout.lock().resync(&device, Instant::now());
                if let Some(ask) = ask {
                    (served.ask)(DaemonAsk::Snapshot(ask));
                }
            }
            FromDevice::Screen { on } => {
                // Before the daemon names its run, its hello asks for the
                // snapshot: nothing to answer now.
                let ask = served.fanout.lock().set_screen(&device, *on);
                if let Some(ask) = ask {
                    (served.ask)(DaemonAsk::Snapshot(ask));
                }
                // Turned off, it is told the run: sent now.
                served.wake(&[device]);
            }
            _ => return false,
        }
        true
    }

    /// Start session `id`'s entries thread, unless it runs: whether this
    /// started it (it then builds and sends the entries at once).
    fn start_reading(&self, served: &Arc<Served>, id: &str) -> bool {
        if served.reading.swap(true, Ordering::Relaxed) {
            return false;
        }
        let weak = Arc::downgrade(served);
        let host = Arc::clone(&self.0.host);
        let id = id.to_string();
        let started = std::thread::Builder::new()
            .name("kriyon-remote-entries".into())
            .spawn(move || reading(&weak, &host, &id));
        if started.is_err() {
            served.reading.store(false, Ordering::Relaxed);
        }
        true
    }

    /// Close `device`'s stream of session `id`, the one woken by `wake`: a
    /// stream that was superseded since (the device dialed again) closes
    /// nothing, so its late end never closes the new one.
    fn close_session(&self, served: &Served, id: &str, device: &EndpointId, wake: &Arc<Notify>) {
        let ours = served
            .wakers
            .lock()
            .get(device)
            .is_some_and(|held| Arc::ptr_eq(held, wake));
        if ours {
            self.drop_stream(served, id, device);
        }
    }

    /// Every session stream of `device`, closed now: it dialed again.
    fn drop_streams_of(&self, device: &EndpointId) {
        let sessions: Vec<(String, Arc<Served>)> = self
            .0
            .sessions
            .lock()
            .iter()
            .map(|(id, served)| (id.clone(), Arc::clone(served)))
            .collect();
        for (id, served) in sessions {
            let open = served.wakers.lock().remove(device);
            if let Some(wake) = open {
                // Its writer, if still waiting, wakes to find nothing for it.
                wake.notify_one();
                self.drop_stream(&served, &id, device);
            }
        }
    }

    fn drop_stream(&self, served: &Served, id: &str, device: &EndpointId) {
        // Its reader is kept for a stream it opens again (a reconnect), no
        // longer on the stream it read on.
        {
            let mut readers = served.readers.lock();
            let mut parked = served.parked.lock();
            if let Some(reader) = readers.remove(device) {
                parked.insert(*device, (reader, false));
            } else if let Some((_, live)) = parked.get_mut(device) {
                *live = false;
            }
        }
        let open = {
            let mut fanout = served.fanout.lock();
            fanout.close(device);
            fanout.open_count()
        };
        served.wakers.lock().remove(device);
        served.history_wanted.lock().remove(device);
        // Not if the session is served afresh and a device opened it there
        // (a stream of the old one ending late).
        if open == 0 && !self.is_onlooked(id) {
            // Off the runtime (it tells the session's daemon); not awaited,
            // as this ends a stream's task.
            let host = Arc::clone(&self.0.host);
            let id = id.to_string();
            tokio::task::spawn_blocking(move || host.set_onlooked(&id, false));
        }
    }
}

/// What devices heard, if it isn't `told` (what a joining device was just
/// told); when nothing was heard yet, `told` becomes it.
fn heard_since<T: Clone + PartialEq>(heard: &Mutex<Option<T>>, told: T) -> Option<T> {
    let mut heard = heard.lock();
    match heard.as_ref() {
        None => {
            *heard = Some(told);
            None
        }
        Some(heard) => (*heard != told).then(|| heard.clone()),
    }
}

/// Write a device's control queue out as it fills.
async fn write_control(mut writer: MessageWriter<ToDevice>, out: Arc<ControlOut>) {
    loop {
        let next = out.queue.lock().pop();
        match next {
            Some(frame) => {
                if writer.send_encoded(&frame).await.is_err() {
                    return;
                }
            }
            None => out.wake.notified().await,
        }
    }
}

/// Write one device's session stream out: its queue in the fan-out, and the
/// answers to what it sent (acks, refusals).
async fn write_session(
    mut writer: MessageWriter<ToDevice>,
    served: Arc<Served>,
    device: EndpointId,
    wake: Arc<Notify>,
    mut answered: tokio::sync::mpsc::Receiver<ToDevice>,
) {
    loop {
        // Superseded by a newer stream of this device's: this one ends.
        let ours = served
            .wakers
            .lock()
            .get(&device)
            .is_some_and(|held| Arc::ptr_eq(held, &wake));
        if !ours {
            writer.finish();
            return;
        }
        while let Ok(answer) = answered.try_recv() {
            if writer.send(&answer).await.is_err() {
                return;
            }
        }
        // Coalesced output whose time came goes to every device following.
        let flushed = served.fanout.lock().flush_due(Instant::now());
        if let Some(asks) = flushed {
            served.ask_all(asks);
            served.wake_all();
        }
        let next = served.fanout.lock().pop(&device);
        match next {
            Pop::Frame(frame) => {
                if writer.send_encoded(&frame).await.is_err() {
                    return;
                }
            }
            Pop::Ask(ask) => (served.ask)(DaemonAsk::Snapshot(ask)),
            Pop::Wait(at) => {
                tokio::select! {
                    () = wake.notified() => {}
                    () = tokio::time::sleep_until(at.into()) => {}
                }
            }
            Pop::Empty => {
                if served.ended.load(Ordering::Relaxed) {
                    writer.finish();
                    return;
                }
                wake.notified().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::device::DeviceLink;
    use kriyon_remote::compress::{decompress, Kind};
    use kriyon_remote::message::{Epoch, Holder};

    use super::*;
    use kriyon_core::session::SessionStatus;
    use kriyon_core::standing::StandingState;
    use kriyon_remote::message::{Entry, EntryKind};

    use crate::test_support::host_world::*;

    #[test]
    fn an_opened_session_shows_its_snapshot_then_its_updates() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (_sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            assert!(
                world.fake.onlooked.lock().contains("s"),
                "a device looks on"
            );
            answer(&world, id, b"the screen");
            let ToDevice::Snapshot {
                run,
                bytes,
                skipped,
                ..
            } = next(&mut sr).await
            else {
                panic!("a snapshot first")
            };
            assert_eq!((run, skipped), (1, false));
            assert_eq!(
                decompress(Kind::Snapshot, &bytes).expect("snapshot"),
                b"the screen"
            );
            let _ = world.serve.on_event("s", DaemonEvent::Output(b"typed"));
            let ToDevice::Update { seq, bytes, .. } = next(&mut sr).await else {
                panic!("an update")
            };
            assert_eq!(seq, 1);
            assert_eq!(decompress(Kind::Update, &bytes).expect("update"), b"typed");
        });
    }

    /// A device whose `Hello` says it takes updates streamed gets them as one
    /// zstd stream, started anew with its snapshot.
    #[test]
    fn a_device_speaking_a_newer_minor_gets_its_updates_streamed() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device_speaking(
                &world,
                3,
                Role::Viewer,
                kriyon_remote::compress::STREAMED_UPDATES_MINOR,
            )
            .await;
            let (_sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"the screen");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            let mut stream = kriyon_remote::compress::StreamUnpacker::new().expect("stream");
            for (at, chunk) in [&b"first"[..], b"second"].into_iter().enumerate() {
                let _ = world.serve.on_event("s", DaemonEvent::Output(chunk));
                let ToDevice::Update { bytes, .. } = next(&mut sr).await else {
                    panic!("an update")
                };
                assert_eq!(stream.unpack(&bytes), Ok(chunk.to_vec()), "update {at}");
            }
        });
    }

    /// A burst of output right after an update waits out the coalescing
    /// window, then reaches the device as one update.
    #[test]
    fn a_burst_of_output_reaches_the_device_as_one_update() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (_sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"the screen");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            for chunk in [&b"first"[..], b"a", b"b", b"c"] {
                let _ = world.serve.on_event("s", DaemonEvent::Output(chunk));
            }
            let mut got = Vec::new();
            while got.len() < 2 {
                let ToDevice::Update { seq, bytes, .. } = next(&mut sr).await else {
                    panic!("an update")
                };
                got.push((seq, decompress(Kind::Update, &bytes).expect("update")));
            }
            assert_eq!(got, [(1, b"first".to_vec()), (2, b"abc".to_vec())]);
        });
    }

    /// The host's window gave the session a new size: each device starts
    /// over from a snapshot, which carries the size, or it draws the new
    /// output at the old width (seen on the Windows test PC).
    #[test]
    fn a_host_resize_gives_each_device_a_fresh_snapshot() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (_sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"before");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            world.serve.resized("s");
            let again = asked(&world).await;
            answer(&world, again, b"after");
            let ToDevice::Snapshot { bytes, skipped, .. } = next(&mut sr).await else {
                panic!("a fresh snapshot")
            };
            assert!(!skipped, "nothing was dropped");
            assert_eq!(
                decompress(Kind::Snapshot, &bytes).expect("snapshot"),
                b"after"
            );
        });
    }

    #[test]
    fn a_slow_device_skips_ahead_while_a_fast_one_follows() {
        /// Big chunks: small ones each wait out the coalescing window, and
        /// the test ran for minutes.
        const CHUNK: usize = 64 * 1024;
        run(async {
            let world = world().await;
            let (_a, fast_link, _acw, _acr) = device(&world, 3, Role::Viewer).await;
            let (_b, slow_link, _bcw, _bcr) = device(&world, 4, Role::Viewer).await;
            let (_fw, mut fast) = open(&fast_link).await;
            let first = asked(&world).await;
            answer(&world, first, b"a");
            let (_sw, mut slow) = open(&slow_link).await;
            let second = asked(&world).await;
            answer(&world, second, b"b");
            assert!(matches!(next(&mut fast).await, ToDevice::Snapshot { .. }));
            assert!(matches!(next(&mut slow).await, ToDevice::Snapshot { .. }));
            // Incompressible output, far past the per-device queue, while the
            // slow device reads nothing and the fast one reads everything.
            let mut noise = 1_u64;
            let total = 3 * SESSION_QUEUE_LIMIT / CHUNK;
            for _ in 0..total {
                let chunk: Vec<u8> = (0..CHUNK)
                    .map(|_| {
                        noise = noise
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1);
                        noise.to_le_bytes()[7]
                    })
                    .collect();
                let _ = world.serve.on_event("s", DaemonEvent::Output(&chunk));
                let ToDevice::Update { .. } = next(&mut fast).await else {
                    panic!("the fast device follows every update")
                };
            }
            // The slow one starts over from a fresh snapshot, marked skipped.
            let resnap = asked(&world).await;
            answer(&world, resnap, b"now");
            let mut skipped = false;
            for _ in 0..(total + 2) {
                if let ToDevice::Snapshot { skipped: true, .. } = next(&mut slow).await {
                    skipped = true;
                    break;
                }
            }
            assert!(skipped, "the slow device was told it skipped ahead");
        });
    }

    #[test]
    fn a_session_that_does_not_exist_is_refused() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Controller).await;
            let (mut writer, mut reader) = link.open_stream().await.expect("stream");
            writer
                .send(&FromDevice::Open {
                    session_id: "nope".into(),
                    screen: true,
                })
                .await
                .expect("open");
            assert_eq!(
                next(&mut reader).await,
                ToDevice::Refused {
                    reason: RefuseReason::NoSuchSession
                }
            );
        });
    }

    #[test]
    fn every_device_hears_the_project_list_when_it_changes() {
        run(async {
            let world = world().await;
            let (_v, _vl, _vw, mut viewer) = device(&world, 3, Role::Viewer).await;
            let renamed = vec![kriyon_remote::message::ProjectInfo {
                id: "p".into(),
                name: "renamed".into(),
                parked: true,
            }];
            *world.fake.projects.lock() = renamed.clone();
            world.serve.sessions_changed();
            let mut heard = None;
            for _ in 0..3 {
                if let ToDevice::ProjectList { projects } = next(&mut viewer).await {
                    heard = Some(projects);
                    break;
                }
            }
            assert_eq!(heard, Some(renamed), "a Viewer hears it too");
            // Looked at again only every so often by the tick, or at once
            // when told a project changed.
            let again = vec![kriyon_remote::message::ProjectInfo {
                id: "p".into(),
                name: "again".into(),
                parked: false,
            }];
            *world.fake.projects.lock() = again.clone();
            world.serve.sessions_changed();
            world.serve.heartbeat(8);
            assert!(matches!(
                next(&mut viewer).await,
                ToDevice::Heartbeat { at: 8, .. }
            ));
            world.serve.projects_changed();
            assert_eq!(
                next(&mut viewer).await,
                ToDevice::ProjectList { projects: again }
            );
            // Unchanged: not sent again.
            world.serve.sessions_changed();
            world.serve.heartbeat(9);
            assert!(matches!(
                next(&mut viewer).await,
                ToDevice::Heartbeat { at: 9, .. }
            ));
        });
    }

    #[test]
    fn the_plans_use_is_told_after_welcome_and_when_it_changes() {
        run(async {
            let world = world().await;
            let (_phone, _link, _cw, mut cr) = device(&world, 3, Role::Viewer).await;
            let used = kriyon_remote::message::PlanUsage {
                five_hour: Some(kriyon_remote::message::UsageWindow {
                    used_percent: 40,
                    resets_at_ms: Some(9_000),
                }),
                weekly: None,
            };
            *world.fake.usage.lock() = used;
            world.serve.sessions_changed();
            loop {
                match next(&mut cr).await {
                    ToDevice::Usage { usage } => {
                        assert_eq!(usage, used);
                        break;
                    }
                    ToDevice::SessionStatus { .. } | ToDevice::ProjectList { .. } => {}
                    other => panic!("{other:?}"),
                }
            }
            // Unchanged: not sent again.
            world.serve.sessions_changed();
            world.serve.heartbeat(9);
            assert!(matches!(
                next(&mut cr).await,
                ToDevice::Heartbeat { at: 9, .. }
            ));
        });
    }

    #[test]
    fn heartbeats_and_session_changes_reach_every_device() {
        run(async {
            let world = world().await;
            let (_phone, _link, _cw, mut cr) = device(&world, 3, Role::Viewer).await;
            world.serve.sessions_changed();
            world.serve.heartbeat(1234);
            // The first status change since Welcome is the whole entry of
            // every session the device hasn't heard through this path.
            let mut saw_heartbeat = false;
            for _ in 0..3 {
                match next(&mut cr).await {
                    ToDevice::Heartbeat { seq: 1, at: 1234 } => {
                        saw_heartbeat = true;
                        break;
                    }
                    ToDevice::SessionStatus { .. } => {}
                    other => panic!("{other:?}"),
                }
            }
            assert!(saw_heartbeat);
            *world.fake.title.lock() = "renamed".into();
            world.serve.sessions_changed();
            assert!(matches!(
                next(&mut cr).await,
                ToDevice::SessionStatus { session } if session.title == "renamed"
            ));
        });
    }

    #[test]
    fn a_device_joining_never_hides_a_change_from_the_others() {
        run(async {
            let world = world().await;
            let session = |id: &str| SessionInfo {
                id: id.into(),
                title: id.into(),
                project_id: "p".into(),
                status: SessionStatus::Idle,
                standing: StandingState::Idle,
                needs_you: false,
                dialog_open: false,
                last_change_ms: 0,
                question: None,
                activity: None,
                running_since_ms: None,
                turn_summary: None,
                question_asked_at: None,
                diff: None,
            };
            // The first device hears no sessions; one starts before the
            // next tick, and a second device joins in between.
            *world.fake.sessions.lock() = Some(vec![]);
            let (_one, _l1, _w1, mut first) = device(&world, 3, Role::Viewer).await;
            *world.fake.sessions.lock() = Some(vec![session("t")]);
            let (_two, _l2, _w2, _second) = device(&world, 4, Role::Viewer).await;
            world.serve.sessions_changed();
            world.serve.heartbeat(7);
            let mut heard = Vec::new();
            loop {
                match next(&mut first).await {
                    ToDevice::SessionList { sessions } => heard = sessions,
                    ToDevice::SessionStatus { session } => heard.push(session),
                    ToDevice::Heartbeat { at: 7, .. } => break,
                    _ => {}
                }
            }
            assert_eq!(heard, vec![session("t")]);
        });
    }

    #[test]
    fn devices_hear_the_sessions_in_the_hosts_order() {
        run(async {
            let world = world().await;
            let session = |id: &str| SessionInfo {
                id: id.into(),
                title: id.into(),
                project_id: "p".into(),
                status: SessionStatus::Idle,
                standing: StandingState::Idle,
                needs_you: false,
                dialog_open: false,
                last_change_ms: 0,
                question: None,
                activity: None,
                running_since_ms: None,
                turn_summary: None,
                question_asked_at: None,
                diff: None,
            };
            let ids = |list: &[SessionInfo]| -> Vec<String> {
                list.iter().map(|info| info.id.clone()).collect()
            };
            let order: Vec<SessionInfo> = ["m", "z", "a", "q", "b"].map(session).into();
            *world.fake.sessions.lock() = Some(order.clone());
            let (_phone, _link, _cw, mut cr) = device(&world, 3, Role::Viewer).await;
            // Its list as the host keeps it (longest-waiting first, as the
            // desktop shows it), however it changes.
            let mut reordered = order.clone();
            reordered.reverse();
            *world.fake.sessions.lock() = Some(reordered.clone());
            world.serve.sessions_changed();
            loop {
                match next(&mut cr).await {
                    ToDevice::SessionList { sessions } => {
                        assert_eq!(ids(&sessions), ids(&reordered));
                        break;
                    }
                    ToDevice::ProjectList { .. } | ToDevice::SessionStatus { .. } => {}
                    other => panic!("{other:?}"),
                }
            }
            // One gone: the rest, still in order.
            reordered.remove(1);
            *world.fake.sessions.lock() = Some(reordered.clone());
            world.serve.sessions_changed();
            loop {
                match next(&mut cr).await {
                    ToDevice::SessionList { sessions } => {
                        assert_eq!(ids(&sessions), ids(&reordered));
                        break;
                    }
                    ToDevice::ProjectList { .. } | ToDevice::SessionStatus { .. } => {}
                    other => panic!("{other:?}"),
                }
            }
        });
    }

    #[test]
    fn a_removed_device_is_cut_off_mid_stream_and_stops_looking_on() {
        run(async {
            let world = world().await;
            let (phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (_sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            world.fake.paired.lock().remove(&phone.id());
            world.host.cut_off(&phone.id());
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(10), link.closed())
                    .await
                    .expect("closed"),
                Some(CloseCode::NotPaired)
            );
            let deadline = Instant::now() + Duration::from_secs(10);
            while world.fake.onlooked.lock().contains("s") {
                assert!(Instant::now() < deadline, "still counted as looking on");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
    }

    #[test]
    fn a_viewers_typing_is_refused() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            sw.send(&FromDevice::Input {
                run: 1,
                epoch: Epoch {
                    host_boot_id: 5,
                    counter: 0,
                },
                seen_seq: 0,
                bytes: b"rm -rf".to_vec(),
                write_id: 1,
            })
            .await
            .expect("input");
            assert_eq!(
                next(&mut sr).await,
                ToDevice::WriteRefused {
                    write_id: 1,
                    reason: RefuseReason::NotAllowed
                }
            );
        });
    }

    fn note(key: &str, text: &str) -> kriyon_core::readable::Keyed {
        kriyon_core::readable::Keyed {
            key: key.into(),
            kind: EntryKind::Note { text: text.into() },
        }
    }

    /// The next `Entries` or `EntriesUnavailable` on a session stream,
    /// past screen frames.
    async fn next_entries(sr: &mut MessageReader<ToDevice>) -> ToDevice {
        loop {
            let message = next(sr).await;
            if matches!(
                message,
                ToDevice::Entries { .. } | ToDevice::EntriesUnavailable { .. }
            ) {
                return message;
            }
        }
    }

    /// The next `History` part on a session stream, past screen frames.
    async fn next_history(sr: &mut MessageReader<ToDevice>) -> ToDevice {
        loop {
            let message = next(sr).await;
            if matches!(message, ToDevice::History { .. }) {
                return message;
            }
        }
    }

    /// The history ids the session's daemon was asked for, once there are
    /// `n`.
    async fn history_asked(world: &World, n: usize) -> Vec<RequesterId> {
        for _ in 0..200 {
            let asked = world.history_asks.lock().clone();
            if asked.len() >= n {
                return asked;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the daemon was never asked for its history");
    }

    #[test]
    fn a_device_asking_for_earlier_output_gets_the_daemons_history() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            sw.send(&FromDevice::RequestHistory { request: 9 })
                .await
                .expect("asked");
            let history = history_asked(&world, 1).await[0];
            let _ = world.serve.on_event(
                "s",
                DaemonEvent::History {
                    id: history,
                    bytes: b"$ cargo test\r\n",
                },
            );
            let _ = world.serve.on_event(
                "s",
                DaemonEvent::History {
                    id: history,
                    bytes: b"ok\r\n",
                },
            );
            let _ = world
                .serve
                .on_event("s", DaemonEvent::HistoryEnd { id: history });
            let mut parts = kriyon_remote::history::HistoryParts::new(9);
            let earlier = parts
                .add(&next_history(&mut sr).await)
                .expect("joins")
                .expect("one part");
            assert_eq!(earlier.cols, 80, "the session's width now");
            assert_eq!(earlier.bytes, b"$ cargo test\r\nok\r\n");
        });
    }

    /// The next `HistoryCut` or `History` part, past screen frames.
    async fn next_history_or_cut(sr: &mut MessageReader<ToDevice>) -> ToDevice {
        loop {
            let message = next(sr).await;
            if matches!(
                message,
                ToDevice::History { .. } | ToDevice::HistoryCut { .. }
            ) {
                return message;
            }
        }
    }

    #[test]
    fn a_device_that_keeps_reopening_a_session_gets_its_screen_at_a_pace() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            // Each reopen makes the daemon draw the whole screen for it.
            // (It lets each stream go as it opens the next: a link carries
            // few at once.)
            let mut stream = open(&link).await;
            for _ in 0..(OPEN_BURST + 8) {
                stream = open(&link).await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            let asked_at_once = world.asks.lock().len();
            assert!(
                asked_at_once <= OPEN_BURST as usize,
                "a few at once, the rest one a second: {asked_at_once} snapshots asked"
            );
            // None is refused or lost: the next comes in its turn.
            tokio::time::sleep(Duration::from_millis(1200)).await;
            assert!(world.asks.lock().len() > asked_at_once);
            drop(stream);
        });
    }

    #[test]
    fn a_reopen_that_waited_its_turn_leaves_a_newer_stream_alone() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let mut stream = open(&link).await;
            for _ in 1..OPEN_BURST {
                stream = open(&link).await;
            }
            // One more waits its turn; the device opens the session again
            // meanwhile (its app came back, say), for its entries only.
            let waiting = open(&link).await;
            drop(stream);
            tokio::time::sleep(Duration::from_millis(100)).await;
            let (mut sw, mut sr) = open_with(&link, false).await;
            tokio::time::sleep(kriyon_remote::screen::RESYNC_EVERY + Duration::from_millis(300))
                .await;
            // The newer stream is still the device's: it is answered there.
            sw.send(&FromDevice::RequestHistory { request: 7 })
                .await
                .expect("asked");
            let history = history_asked(&world, 1).await[0];
            let _ = world
                .serve
                .on_event("s", DaemonEvent::HistoryEnd { id: history });
            let answered =
                tokio::time::timeout(Duration::from_secs(5), next_history(&mut sr)).await;
            assert!(
                matches!(answered, Ok(ToDevice::History { request: 7, .. })),
                "the stream that waited took its place: {answered:?}"
            );
            drop(waiting);
        });
    }

    #[test]
    fn a_device_that_keeps_asking_for_earlier_output_is_taken_up_once_a_second() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            for request in 1..=30 {
                sw.send(&FromDevice::RequestHistory { request })
                    .await
                    .expect("asked");
            }
            let history = history_asked(&world, 1).await[0];
            let _ = world
                .serve
                .on_event("s", DaemonEvent::HistoryEnd { id: history });
            // The first is answered; the rest wait their turn off the stream,
            // each taking the place of the one before.
            assert!(matches!(
                next_history(&mut sr).await,
                ToDevice::History { request: 1, .. }
            ));
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(
                world.history_asks.lock().len(),
                1,
                "the daemon isn't asked again for a flood"
            );
            // The newest is not lost: it is taken up in its turn.
            let second = history_asked(&world, 2).await[1];
            let _ = world
                .serve
                .on_event("s", DaemonEvent::HistoryEnd { id: second });
            assert!(matches!(
                next_history(&mut sr).await,
                ToDevice::History { request: 30, .. }
            ));
        });
    }

    #[test]
    fn what_a_device_types_isnt_held_behind_its_asks_for_earlier_output() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            for request in 1..=3 {
                sw.send(&FromDevice::RequestHistory { request })
                    .await
                    .expect("asked");
            }
            sw.send(&FromDevice::Input {
                run: 1,
                epoch: Epoch {
                    host_boot_id: 5,
                    counter: 0,
                },
                seen_seq: 0,
                bytes: b"x".to_vec(),
                write_id: 1,
            })
            .await
            .expect("input");
            // The asks wait their turn off the stream: the next message is
            // read at once.
            let answered =
                tokio::time::timeout(kriyon_remote::history::HISTORY_EVERY / 2, next(&mut sr))
                    .await;
            assert_eq!(
                answered,
                Ok(ToDevice::WriteRefused {
                    write_id: 1,
                    reason: RefuseReason::NotAllowed
                })
            );
        });
    }

    #[test]
    fn only_a_devices_latest_ask_for_earlier_output_is_answered() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            sw.send(&FromDevice::RequestHistory { request: 1 })
                .await
                .expect("asked");
            let history = history_asked(&world, 1).await[0];
            // The daemon is slow; the device asks again (it waits for one
            // answer at a time, so its first ask is nothing to it now).
            sw.send(&FromDevice::RequestNewestHistory { request: 2 })
                .await
                .expect("asked");
            tokio::time::sleep(kriyon_remote::history::HISTORY_EVERY + Duration::from_millis(300))
                .await;
            assert_eq!(world.history_asks.lock().len(), 1, "still the one ask");
            let _ = world.serve.on_event(
                "s",
                DaemonEvent::History {
                    id: history,
                    bytes: b"out",
                },
            );
            let _ = world
                .serve
                .on_event("s", DaemonEvent::HistoryEnd { id: history });
            assert!(
                matches!(
                    next_history(&mut sr).await,
                    ToDevice::History { request: 2, .. }
                ),
                "the first ask's answer is never sent"
            );
        });
    }

    #[test]
    fn a_device_asking_for_the_newest_earlier_output_gets_that_part_alone() {
        run(async {
            let world = world().await;
            let (_new, newest_link, _cw1, _cr1) = device(&world, 3, Role::Viewer).await;
            let (_all, whole_link, _cw2, _cr2) = device(&world, 4, Role::Viewer).await;
            let (mut sw1, mut sr1) = open(&newest_link).await;
            let (mut sw2, mut sr2) = open(&whole_link).await;
            sw1.send(&FromDevice::RequestNewestHistory { request: 5 })
                .await
                .expect("asked");
            let history = history_asked(&world, 1).await[0];
            sw2.send(&FromDevice::RequestHistory { request: 6 })
                .await
                .expect("asked");
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(world.history_asks.lock().len(), 1, "asked once for both");
            let raw: Vec<u8> = (0..20_000)
                .flat_map(|i| format!("line {i:06} of the build\r\n").into_bytes())
                .collect();
            let _ = world.serve.on_event(
                "s",
                DaemonEvent::History {
                    id: history,
                    bytes: &raw,
                },
            );
            let _ = world
                .serve
                .on_event("s", DaemonEvent::HistoryEnd { id: history });
            let mut newest = kriyon_remote::history::HistoryParts::new(5);
            let earlier = loop {
                if let Some(done) = newest
                    .add(&next_history_or_cut(&mut sr1).await)
                    .expect("joins")
                {
                    break done;
                }
            };
            let (want, older) = kriyon_remote::history::newest_history(&raw);
            assert_eq!(earlier.bytes, want);
            assert_eq!(earlier.older as usize, older);
            let mut whole = kriyon_remote::history::HistoryParts::new(6);
            let all = loop {
                if let Some(done) = whole.add(&next_history(&mut sr2).await).expect("joins") {
                    break done;
                }
            };
            assert_eq!(all.bytes, raw, "the whole of it, as asked");
            assert_eq!(all.older, 0);
        });
    }

    #[test]
    fn devices_asking_while_the_daemon_answers_share_its_one_answer() {
        run(async {
            let world = world().await;
            let (_a, link_a, _cwa, _cra) = device(&world, 3, Role::Viewer).await;
            let (_b, link_b, _cwb, _crb) = device(&world, 4, Role::Viewer).await;
            let (mut swa, mut sra) = open(&link_a).await;
            let (mut swb, mut srb) = open(&link_b).await;
            swa.send(&FromDevice::RequestHistory { request: 1 })
                .await
                .expect("asked");
            let history = history_asked(&world, 1).await[0];
            swb.send(&FromDevice::RequestHistory { request: 2 })
                .await
                .expect("asked");
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(world.history_asks.lock().len(), 1, "asked once");
            let _ = world.serve.on_event(
                "s",
                DaemonEvent::History {
                    id: history,
                    bytes: b"out",
                },
            );
            let _ = world
                .serve
                .on_event("s", DaemonEvent::HistoryEnd { id: history });
            for (request, sr) in [(1, &mut sra), (2, &mut srb)] {
                let mut parts = kriyon_remote::history::HistoryParts::new(request);
                let earlier = parts.add(&next_history(sr).await).expect("joins");
                assert_eq!(earlier.expect("one part").bytes, b"out");
            }
        });
    }

    #[test]
    fn a_device_joining_a_session_already_read_gets_its_entries_at_once() {
        // Measured with the speed probe: a reader joining while the entries
        // thread slept waited for its tick, ~480 ms on loopback.
        run(async {
            let world = world().await;
            *world.fake.entries.lock() = Ok(vec![note("k0", "E0")]);
            let (_one, first, _cw1, _cr1) = device(&world, 3, Role::Viewer).await;
            let (mut sw1, mut sr1) = open_with(&first, false).await;
            sw1.send(&FromDevice::RequestEntries { since: 0 })
                .await
                .expect("asked");
            next_entries(&mut sr1).await;
            let (_two, second, _cw2, _cr2) = device(&world, 4, Role::Viewer).await;
            let (mut sw2, mut sr2) = open_with(&second, false).await;
            let asked_at = Instant::now();
            sw2.send(&FromDevice::RequestEntries { since: 0 })
                .await
                .expect("asked");
            next_entries(&mut sr2).await;
            let took = asked_at.elapsed();
            assert!(took < ENTRIES_EVERY / 4, "first entries took {took:?}");
        });
    }

    #[test]
    fn a_device_reading_a_long_session_pages_back_through_its_older_entries() {
        run(async {
            let world = world().await;
            let all: Vec<_> = (0..260)
                .map(|n| note(&format!("k{n}"), &format!("E{n}")))
                .collect();
            *world.fake.entries.lock() = Ok(all);
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            sw.send(&FromDevice::RequestEntries { since: 0 })
                .await
                .expect("asked");
            let mut lowest = None;
            while lowest.is_none() {
                let ToDevice::Entries { from, .. } = next_entries(&mut sr).await else {
                    panic!("entries");
                };
                lowest = Some(from);
            }
            let below = lowest.expect("the window's start");
            sw.send(&FromDevice::OlderEntries {
                request: 4,
                below,
                cursor: String::new(),
            })
            .await
            .expect("asked");
            let page = loop {
                if let message @ ToDevice::OlderEntries { .. } = next(&mut sr).await {
                    break message;
                }
            };
            let ToDevice::OlderEntries {
                request,
                entries,
                cursor,
                more,
                restart,
            } = page
            else {
                unreachable!()
            };
            assert_eq!(
                (request, cursor.as_str(), more, restart),
                (4, "k10", true, false)
            );
            assert_eq!(entries.len(), 50);
            assert_eq!(
                entries.last().map(|entry| &entry.kind),
                Some(&EntryKind::Note { text: "E59".into() }),
                "just below the window's oldest, E60"
            );
        });
    }

    #[test]
    fn a_viewer_reading_a_session_gets_its_entries_then_only_what_changed() {
        run(async {
            let world = world().await;
            *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            sw.send(&FromDevice::RequestEntries { since: 0 })
                .await
                .expect("asked");
            let ToDevice::Entries { entries, reset, .. } = next_entries(&mut sr).await else {
                panic!("entries");
            };
            assert!(reset);
            assert_eq!(entries.len(), 1);
            *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B")]);
            let ToDevice::Entries { entries, reset, .. } = next_entries(&mut sr).await else {
                panic!("entries");
            };
            assert!(!reset);
            assert_eq!(
                entries,
                vec![Entry {
                    seq: 2,
                    kind: EntryKind::Note { text: "B".into() }
                }]
            );
            // Unchanged: not built again.
            let builds = world.fake.builds.load(std::sync::atomic::Ordering::Relaxed);
            tokio::time::sleep(ENTRIES_EVERY * 3).await;
            assert_eq!(
                world.fake.builds.load(std::sync::atomic::Ordering::Relaxed),
                builds
            );
        });
    }

    /// A Viewer flipping its screen on and off, or on and on, can't make
    /// the host take many snapshots: at most one a second.
    #[test]
    fn a_screen_flipped_on_and_off_in_a_loop_asks_for_one_snapshot_a_second() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, _sr) = open_with(&link, false).await;
            for _ in 0..30 {
                sw.send(&FromDevice::Screen { on: true }).await.expect("on");
                sw.send(&FromDevice::Screen { on: true }).await.expect("on");
                sw.send(&FromDevice::Screen { on: false })
                    .await
                    .expect("off");
            }
            sw.send(&FromDevice::Screen { on: true }).await.expect("on");
            tokio::time::sleep(Duration::from_millis(300)).await;
            let asks = world.asks.lock().len();
            assert_eq!(asks, 1, "{asks} snapshots asked for");
        });
    }

    /// A phone reading entries opens its terminal while Claude asks: the
    /// screen comes, and its size (not typing) is taken, not refused. Seen
    /// on the emulator against the Windows PC: a blank terminal and "This
    /// device isn't allowed to do that."
    #[test]
    fn turning_the_screen_on_while_claude_asks_shows_it_and_takes_the_size() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Controller).await;
            let (mut sw, mut sr) = open_with(&link, false).await;
            assert_eq!(next(&mut sr).await, ToDevice::Run { run: 1 });
            world.fake.gate.lock().set_dialog(Dialog {
                showing: true,
                changed_at_seq: Some(0),
            });
            let epoch = world.fake.gate.lock().control().epoch();
            sw.send(&FromDevice::Screen { on: true }).await.expect("on");
            sw.send(&FromDevice::Resize {
                run: 1,
                epoch,
                cols: 80,
                rows: 30,
                write_id: 2,
            })
            .await
            .expect("size");
            let id = asked(&world).await;
            answer(&world, id, b"asking");
            let mut heard = Vec::new();
            for _ in 0..2 {
                heard.push(next(&mut sr).await);
            }
            assert!(
                heard.iter().any(|m| matches!(m, ToDevice::Snapshot { .. })),
                "{heard:?}"
            );
            assert!(
                heard
                    .iter()
                    .any(|m| matches!(m, ToDevice::InputAck { write_id: 2, .. })),
                "{heard:?}"
            );
        });
    }

    #[test]
    fn a_session_opened_for_its_entries_sends_no_screen_until_turned_on() {
        run(async {
            let world = world().await;
            *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open_with(&link, false).await;
            // No screen, but its run, to write to Claude from its entries.
            assert_eq!(next(&mut sr).await, ToDevice::Run { run: 1 });
            sw.send(&FromDevice::RequestEntries { since: 0 })
                .await
                .expect("asked");
            assert!(matches!(next(&mut sr).await, ToDevice::Entries { .. }));
            assert!(world.fake.onlooked.lock().contains("s"), "an onlooker");
            assert!(world.asks.lock().is_empty(), "no snapshot asked for");
            let _ = world.serve.on_event("s", DaemonEvent::Output(b"unseen"));
            // On: a snapshot, then output.
            sw.send(&FromDevice::Screen { on: true }).await.expect("on");
            let id = asked(&world).await;
            answer(&world, id, b"screen");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            let _ = world.serve.on_event("s", DaemonEvent::Output(b"seen"));
            assert!(matches!(next(&mut sr).await, ToDevice::Update { .. }));
            // Off: no more output, but the run again; the entries go on.
            sw.send(&FromDevice::Screen { on: false })
                .await
                .expect("off");
            assert_eq!(next(&mut sr).await, ToDevice::Run { run: 1 });
            let _ = world.serve.on_event("s", DaemonEvent::Output(b"unseen"));
            *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B")]);
            assert!(
                matches!(next(&mut sr).await, ToDevice::Entries { .. }),
                "not an update"
            );
        });
    }

    #[test]
    fn a_device_that_stops_reading_gets_no_more_entries_and_nothing_is_built_for_it() {
        run(async {
            let world = world().await;
            *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            sw.send(&FromDevice::RequestEntries { since: 0 })
                .await
                .expect("asked");
            assert!(matches!(
                next_entries(&mut sr).await,
                ToDevice::Entries { .. }
            ));
            sw.send(&FromDevice::StopEntries).await.expect("stopped");
            tokio::time::sleep(ENTRIES_EVERY * 2).await;
            let builds = world.fake.builds.load(std::sync::atomic::Ordering::Relaxed);
            *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B")]);
            tokio::time::sleep(ENTRIES_EVERY * 3).await;
            assert_eq!(
                world.fake.builds.load(std::sync::atomic::Ordering::Relaxed),
                builds,
                "nobody reads: nothing built"
            );
            // The stream is still served: a resync still gets a screen, and
            // no entries came before it.
            sw.send(&FromDevice::Resync).await.expect("resync");
            let id = asked(&world).await;
            answer(&world, id, b"y");
            loop {
                match next(&mut sr).await {
                    ToDevice::Snapshot { .. } => break,
                    ToDevice::Entries { .. } => panic!("entries after stopping"),
                    _ => {}
                }
            }
        });
    }

    /// Reading again on its stream, or on a new one after its link dropped,
    /// a device that has all it was sent gets only what changed meanwhile.
    #[test]
    fn a_device_reading_again_with_all_it_was_sent_gets_only_what_changed() {
        run(async {
            let world = world().await;
            *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            sw.send(&FromDevice::RequestEntries { since: 0 })
                .await
                .expect("asked");
            let ToDevice::Entries { entries, reset, .. } = next_entries(&mut sr).await else {
                panic!("entries")
            };
            assert!(reset);
            let since = entries.iter().map(|entry| entry.seq).max().expect("one");
            sw.send(&FromDevice::StopEntries).await.expect("stopped");
            *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B")]);
            sw.send(&FromDevice::RequestEntries { since })
                .await
                .expect("asked again");
            let ToDevice::Entries { entries, reset, .. } = next_entries(&mut sr).await else {
                panic!("entries")
            };
            assert!(!reset, "resumed");
            assert_eq!(entries.len(), 1, "only the new one: {entries:?}");
            // A new stream (its link dropped) with all it was sent: the same.
            let since = entries[0].seq;
            drop((sw, sr));
            let (mut sw, mut sr) = open(&link).await;
            *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B"), note("c", "C")]);
            sw.send(&FromDevice::RequestEntries { since })
                .await
                .expect("asked on the new stream");
            let ToDevice::Entries { entries, reset, .. } = next_entries(&mut sr).await else {
                panic!("entries")
            };
            assert!(!reset, "resumed on a new stream");
            assert_eq!(entries.len(), 1, "only the new one: {entries:?}");
            // Having less than it was sent: the window again, with a reset.
            drop((sw, sr));
            let (mut sw, mut sr) = open(&link).await;
            sw.send(&FromDevice::RequestEntries { since: since - 1 })
                .await
                .expect("asked with less");
            let ToDevice::Entries { reset, .. } = next_entries(&mut sr).await else {
                panic!("entries")
            };
            assert!(reset);
        });
    }

    #[test]
    fn with_the_companion_off_a_device_is_told_entries_are_unavailable() {
        run(async {
            let world = world().await;
            *world.fake.entries.lock() = Err(EntriesUnavailable::CompanionOff);
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Controller).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            sw.send(&FromDevice::RequestEntries { since: 0 })
                .await
                .expect("asked");
            assert_eq!(
                next_entries(&mut sr).await,
                ToDevice::EntriesUnavailable {
                    reason: EntriesUnavailable::CompanionOff
                }
            );
        });
    }

    #[test]
    fn every_refused_write_is_answered_however_many_there_are() {
        // The answer to a write is what the device waits on, instead of
        // an InputAck: the refusal limit never drops one.
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (mut sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            let writes = kriyon_remote::link_policy::REFUSALS_PER_WINDOW + 10;
            let epoch = Epoch {
                host_boot_id: 5,
                counter: 0,
            };
            for _ in 0..writes {
                sw.send(&typing(epoch, 0, b"x")).await.expect("input");
            }
            for _ in 0..writes {
                assert_eq!(
                    next(&mut sr).await,
                    ToDevice::WriteRefused {
                        write_id: 1,
                        reason: RefuseReason::NotAllowed
                    }
                );
            }
        });
    }

    #[test]
    fn closing_a_session_ends_its_device_streams() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (_sw, mut sr) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
            world.serve.detach("s");
            let ended = tokio::time::timeout(Duration::from_secs(10), sr.next())
                .await
                .expect("the stream ends");
            assert!(matches!(ended, Ok(None) | Err(_)), "{ended:?}");
        });
    }

    #[test]
    fn a_device_that_reconnects_is_served_after_its_old_connection_goes() {
        run(async {
            let world = world().await;
            let (phone, old, _ocw, _ocr) = device(&world, 3, Role::Viewer).await;
            let new = phone.connect(world.host.addr()).await.expect("reconnect");
            let (mut cw, mut cr) = new.open_stream().await.expect("control");
            cw.send(&FromDevice::Hello {
                app_version: "test".into(),
                protocol_minor: 0,
            })
            .await
            .expect("hello");
            assert!(matches!(next(&mut cr).await, ToDevice::Welcome { .. }));
            assert!(matches!(next(&mut cr).await, ToDevice::ProjectList { .. }));
            assert!(matches!(next(&mut cr).await, ToDevice::Usage { .. }));
            drop(old);
            // Let the old connection's end be noticed and cleaned up.
            tokio::time::sleep(Duration::from_millis(500)).await;
            world.serve.heartbeat(42);
            assert!(matches!(
                next(&mut cr).await,
                ToDevice::Heartbeat { at: 42, .. }
            ));
        });
    }

    fn start(project_id: &str, worktree: bool) -> FromDevice {
        FromDevice::StartSession {
            request_id: [7; 16],
            project_id: project_id.into(),
            title: Some("From the phone".into()),
            worktree,
        }
    }

    #[test]
    fn a_controller_starts_a_session_and_hears_its_id() {
        run(async {
            let world = world().await;
            world
                .fake
                .folders
                .lock()
                .insert("p".into(), ProjectFolder::Approved);
            let (phone, _link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            cw.send(&start("p", false)).await.expect("sent");
            assert_eq!(
                next(&mut cr).await,
                ToDevice::StartResult {
                    request_id: [7; 16],
                    session_id: "started".into(),
                }
            );
            assert_eq!(
                world.fake.starts.lock().clone(),
                vec![(
                    phone.id(),
                    RemoteStart {
                        request_id: [7; 16],
                        project_id: "p".into(),
                        title: Some("From the phone".into()),
                    }
                )]
            );
        });
    }

    #[test]
    fn a_start_the_host_may_not_make_is_refused_and_nothing_starts() {
        run(async {
            let world = world().await;
            world
                .fake
                .folders
                .lock()
                .insert("outside".into(), ProjectFolder::NotAllowed);
            world
                .fake
                .folders
                .lock()
                .insert("p".into(), ProjectFolder::Approved);
            let (_c, _cl, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (_v, _vl, mut vw, mut vr) = device(&world, 4, Role::Viewer).await;
            for (message, reason) in [
                (start("outside", false), RefuseReason::FolderNotAllowed),
                (start("gone", false), RefuseReason::NoSuchProject),
                (start("p", true), RefuseReason::NotAllowed),
            ] {
                cw.send(&message).await.expect("sent");
                assert_eq!(
                    next(&mut cr).await,
                    ToDevice::StartRefused {
                        request_id: [7; 16],
                        reason
                    },
                    "{message:?}"
                );
            }
            vw.send(&start("p", false)).await.expect("sent");
            assert_eq!(
                next(&mut vr).await,
                ToDevice::StartRefused {
                    request_id: [7; 16],
                    reason: RefuseReason::NotAllowed
                },
                "a viewer may not start"
            );
            assert!(world.fake.starts.lock().is_empty(), "nothing started");
        });
    }

    #[test]
    fn a_resent_start_that_failed_is_refused_again_and_starts_nothing() {
        run(async {
            let world = world().await;
            world
                .fake
                .folders
                .lock()
                .insert("p".into(), ProjectFolder::Approved);
            world
                .fake
                .started
                .lock()
                .insert([7; 16], Err(RefuseReason::StartFailed));
            let (_c, _cl, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            cw.send(&start("p", false)).await.expect("sent");
            assert_eq!(
                next(&mut cr).await,
                ToDevice::StartRefused {
                    request_id: [7; 16],
                    reason: RefuseReason::StartFailed
                }
            );
            assert!(world.fake.starts.lock().is_empty(), "nothing started again");
        });
    }

    #[test]
    fn a_controller_lists_folders_and_hears_them_by_its_request() {
        run(async {
            let world = world().await;
            let listing = FolderListing {
                path: "/Users/me".into(),
                folders: vec![kriyon_remote::message::FolderInfo {
                    name: "app".into(),
                    is_git: true,
                    is_project: false,
                }],
                more: false,
            };
            *world.fake.folder_listing.lock() = Ok(listing.clone());
            let (_c, _cl, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            cw.send(&FromDevice::ListFolders {
                request: 4,
                path: None,
            })
            .await
            .expect("sent");
            assert_eq!(
                next(&mut cr).await,
                ToDevice::Folders {
                    request: 4,
                    path: listing.path,
                    folders: listing.folders,
                    more: false,
                }
            );
            *world.fake.folder_listing.lock() = Err(RefuseReason::FolderNotAllowed);
            cw.send(&FromDevice::ListFolders {
                request: 5,
                path: Some("/etc".into()),
            })
            .await
            .expect("sent");
            assert_eq!(
                next(&mut cr).await,
                ToDevice::FolderRefused {
                    request: 5,
                    reason: RefuseReason::FolderNotAllowed,
                }
            );
            assert_eq!(
                world.fake.listed.lock().clone(),
                vec![None, Some("/etc".to_string())]
            );
        });
    }

    #[test]
    fn an_added_project_is_in_the_project_list_before_its_answer() {
        run(async {
            let world = world().await;
            let (_c, _cl, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            cw.send(&FromDevice::AddProject {
                request: 9,
                path: "/Users/me".into(),
                new_folder: Some("fresh".into()),
            })
            .await
            .expect("sent");
            let ToDevice::ProjectList { projects } = next(&mut cr).await else {
                panic!("the project list first");
            };
            assert!(projects.iter().any(|p| p.id == "/Users/me/fresh"));
            assert_eq!(
                next(&mut cr).await,
                ToDevice::ProjectAdded {
                    request: 9,
                    project_id: "/Users/me/fresh".into(),
                }
            );
            assert_eq!(
                world.fake.added.lock().clone(),
                vec![("/Users/me".to_string(), Some("fresh".to_string()))]
            );
        });
    }

    #[test]
    fn a_viewer_may_not_browse_or_add_and_the_host_is_not_asked() {
        run(async {
            let world = world().await;
            let (_v, _vl, mut vw, mut vr) = device(&world, 3, Role::Viewer).await;
            vw.send(&FromDevice::ListFolders {
                request: 1,
                path: None,
            })
            .await
            .expect("sent");
            assert_eq!(
                next(&mut vr).await,
                ToDevice::FolderRefused {
                    request: 1,
                    reason: RefuseReason::NotAllowed,
                }
            );
            vw.send(&FromDevice::AddProject {
                request: 2,
                path: "/Users/me".into(),
                new_folder: None,
            })
            .await
            .expect("sent");
            assert_eq!(
                next(&mut vr).await,
                ToDevice::FolderRefused {
                    request: 2,
                    reason: RefuseReason::NotAllowed,
                }
            );
            assert!(world.fake.listed.lock().is_empty());
            assert!(world.fake.added.lock().is_empty());
        });
    }

    #[test]
    fn a_start_that_fails_says_so() {
        run(async {
            let world = world().await;
            world
                .fake
                .folders
                .lock()
                .insert("p".into(), ProjectFolder::Approved);
            *world.fake.start_result.lock() = Err(RefuseReason::StartFailed);
            let (_c, _cl, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            cw.send(&start("p", false)).await.expect("sent");
            assert_eq!(
                next(&mut cr).await,
                ToDevice::StartRefused {
                    request_id: [7; 16],
                    reason: RefuseReason::StartFailed
                }
            );
        });
    }

    #[test]
    fn a_resent_start_gets_the_session_it_made_even_if_the_project_changed_since() {
        run(async {
            let world = world().await;
            // The project went (no folder now), but this request made a session.
            world
                .fake
                .started
                .lock()
                .insert([7; 16], Ok("made-before".into()));
            let (_c, _cl, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            cw.send(&start("p", false)).await.expect("sent");
            assert_eq!(
                next(&mut cr).await,
                ToDevice::StartResult {
                    request_id: [7; 16],
                    session_id: "made-before".into(),
                }
            );
            assert!(world.fake.starts.lock().is_empty(), "nothing started again");
        });
    }

    #[test]
    fn a_devices_push_token_is_kept_for_it_and_nothing_is_said_back() {
        run(async {
            let world = world().await;
            let (phone, _link, mut cw, mut cr) = device(&world, 3, Role::Viewer).await;
            assert!(world.serve.has_devices());
            cw.send(&FromDevice::PushToken {
                key_id: 4,
                sealed: b"sealed".to_vec(),
            })
            .await
            .expect("sent");
            let deadline = Instant::now() + Duration::from_secs(10);
            while world.fake.push_tokens.lock().is_empty() {
                assert!(Instant::now() < deadline, "the token never arrived");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                world.fake.push_tokens.lock().clone(),
                vec![(phone.id(), 4, b"sealed".to_vec())]
            );
            world.serve.heartbeat(5);
            assert!(
                matches!(next(&mut cr).await, ToDevice::Heartbeat { at: 5, .. }),
                "no refusal came first"
            );
        });
    }

    #[test]
    fn a_controller_asks_its_host_to_sign_it_in_and_hears_the_answer() {
        use kriyon_remote::message::SignInAnswer;
        run(async {
            let world = world().await;
            *world.fake.sign_in_answer.lock() = Some(SignInAnswer::Approved);
            let (phone, _link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            cw.send(&FromDevice::RelaySignInAsk {
                user_code: "ABCD1234".into(),
            })
            .await
            .expect("sent");
            loop {
                if let ToDevice::RelaySignInAnswer { answer } = next(&mut cr).await {
                    assert_eq!(answer, SignInAnswer::Approved);
                    break;
                }
            }
            assert_eq!(
                world.fake.sign_in_asks.lock().clone(),
                vec![(phone.id(), "ABCD1234".to_string())]
            );
        });
    }

    #[test]
    fn a_shared_sign_in_nobody_answers_is_declined() {
        use kriyon_remote::message::SignInAnswer;
        run(async {
            let world = world().await;
            let (_phone, _link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            cw.send(&FromDevice::RelaySignInAsk {
                user_code: "ABCD1234".into(),
            })
            .await
            .expect("sent");
            loop {
                if let ToDevice::RelaySignInAnswer { answer } = next(&mut cr).await {
                    assert_eq!(answer, SignInAnswer::Declined);
                    break;
                }
            }
        });
    }

    #[test]
    fn a_device_gives_back_control_and_every_device_hears_the_host_holds_it() {
        run(async {
            let world = world().await;
            let (_phone, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (_sw, _sr, took) = in_control(&world, &link, &mut cw, &mut cr).await;
            cw.send(&FromDevice::ReleaseControl {
                session_id: "s".into(),
            })
            .await
            .expect("give back");
            loop {
                if let ToDevice::Control { holder, epoch, .. } = next(&mut cr).await {
                    assert_eq!(holder, Holder::Host);
                    assert!(epoch.counter > took.counter, "a new epoch");
                    break;
                }
            }
        });
    }

    #[test]
    fn a_device_turning_alerts_off_has_its_push_token_forgotten() {
        run(async {
            let world = world().await;
            let (phone, _link, mut cw, mut cr) = device(&world, 3, Role::Viewer).await;
            cw.send(&FromDevice::PushToken {
                key_id: 4,
                sealed: b"sealed".to_vec(),
            })
            .await
            .expect("sent");
            cw.send(&FromDevice::ForgetPushToken).await.expect("sent");
            world.serve.heartbeat(5);
            assert!(
                matches!(next(&mut cr).await, ToDevice::Heartbeat { at: 5, .. }),
                "no refusal came first"
            );
            let deadline = Instant::now() + Duration::from_secs(10);
            while world
                .fake
                .push_tokens
                .lock()
                .iter()
                .any(|(device, ..)| *device == phone.id())
            {
                assert!(Instant::now() < deadline, "the token was kept");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
    }

    #[test]
    fn a_device_that_reconnects_before_its_old_connection_goes_must_take_control_again() {
        run(async {
            let world = world().await;
            let (phone, old, mut ocw, mut ocr) = device(&world, 3, Role::Controller).await;
            let (_sw, _sr, _epoch) = in_control(&world, &old, &mut ocw, &mut ocr).await;
            // The device gave up on the old link and dialed again; the host
            // hasn't noticed the old one end yet.
            let new = phone.connect(world.host.addr()).await.expect("reconnect");
            let (mut cw, mut cr) = new.open_stream().await.expect("control");
            cw.send(&FromDevice::Hello {
                app_version: "test".into(),
                protocol_minor: 0,
            })
            .await
            .expect("hello");
            assert!(matches!(next(&mut cr).await, ToDevice::Welcome { .. }));
            assert!(matches!(next(&mut cr).await, ToDevice::ProjectList { .. }));
            let deadline = Instant::now() + Duration::from_secs(10);
            while world.fake.gate.lock().control().holder() != Holder::Host {
                assert!(
                    Instant::now() < deadline,
                    "control never went back to the host"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            drop(old);
        });
    }

    /// Every link hears where the host can be reached now, right after its
    /// welcome, so a device paired before the relay was on (or before the
    /// host's address changed) dials what is true now (ADR-0065).
    #[test]
    fn a_welcomed_device_hears_where_the_host_is_reachable() {
        run(async {
            let world = world().await;
            world.serve.set_reachable(
                vec!["10.0.0.7:49731".into()],
                Some("https://relay.example.test/".into()),
            );
            let (_phone, _link, _cw, mut cr) = device(&world, 3, Role::Viewer).await;
            assert_eq!(
                next(&mut cr).await,
                ToDevice::Reachable {
                    addrs: vec!["10.0.0.7:49731".into()],
                    relay_url: Some("https://relay.example.test/".into()),
                }
            );
        });
    }

    /// A device opening a session it has open already (its app restarted
    /// on the same connection, or the host missed a stream's end) gets the
    /// new stream; the old one ends. A refused Open would leave it blank.
    #[test]
    fn a_second_open_from_one_device_takes_over_from_the_first() {
        run(async {
            let world = world().await;
            let (_phone, link, _cw, _cr) = device(&world, 3, Role::Viewer).await;
            let (_ow, mut first) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"one");
            assert!(matches!(next(&mut first).await, ToDevice::Snapshot { .. }));
            let (_nw, mut second) = open(&link).await;
            let id = asked(&world).await;
            answer(&world, id, b"two");
            let ToDevice::Snapshot { bytes, .. } = next(&mut second).await else {
                panic!("the new stream is served")
            };
            assert_eq!(
                decompress(Kind::Snapshot, &bytes).expect("snapshot"),
                b"two"
            );
            // The old stream ends: nothing more comes on it.
            let ended = tokio::time::timeout(Duration::from_secs(5), first.next()).await;
            assert!(
                matches!(ended, Ok(Ok(None) | Err(_))),
                "the old stream ended: {ended:?}"
            );
            let _ = world.serve.on_event("s", DaemonEvent::Output(b"later"));
            assert!(matches!(next(&mut second).await, ToDevice::Update { .. }));
        });
    }

    /// A phone killed and opened again within seconds dials again with the
    /// same key before the host sees its old connection end (QUIC notices
    /// only after its idle timeout). Its new streams must open at once, and
    /// the old connection's streams, ending late, must not close them. Seen
    /// on the emulator: a blank terminal and "This device isn't allowed to
    /// do that." twice.
    #[test]
    fn a_device_that_dials_again_opens_its_sessions_at_once() {
        run(async {
            let world = world().await;
            let (phone, old, _ocw, _ocr) = device(&world, 3, Role::Controller).await;
            let (_osw, mut osr) = open(&old).await;
            let id = asked(&world).await;
            answer(&world, id, b"before");
            assert!(matches!(next(&mut osr).await, ToDevice::Snapshot { .. }));
            // Opened again, the host not knowing the old connection is dead.
            let new = phone.connect(world.host.addr()).await.expect("reconnect");
            let (mut cw, mut cr) = new.open_stream().await.expect("control");
            cw.send(&FromDevice::Hello {
                app_version: "test".into(),
                protocol_minor: 0,
            })
            .await
            .expect("hello");
            assert!(matches!(next(&mut cr).await, ToDevice::Welcome { .. }));
            let (_sw, mut sr) = open(&new).await;
            let id = asked(&world).await;
            answer(&world, id, b"after");
            let ToDevice::Snapshot { bytes, .. } = next(&mut sr).await else {
                panic!("the session opens on the new connection")
            };
            assert_eq!(
                decompress(Kind::Snapshot, &bytes).expect("snapshot"),
                b"after"
            );
            // The old connection goes; the new stream keeps its updates.
            drop(old);
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = world.serve.on_event("s", DaemonEvent::Output(b"later"));
            let ToDevice::Update { bytes, .. } = next(&mut sr).await else {
                panic!("still served")
            };
            assert_eq!(decompress(Kind::Update, &bytes).expect("update"), b"later");
        });
    }

    /// A controller with "s"'s screen open that typed last (an empty
    /// input: nothing reaches the session). No handover since ADR-0063:
    /// typing is all it takes. The epoch everyone heard.
    async fn in_control(
        world: &World,
        link: &DeviceLink,
        _cw: &mut MessageWriter<FromDevice>,
        cr: &mut MessageReader<ToDevice>,
    ) -> (MessageWriter<FromDevice>, MessageReader<ToDevice>, Epoch) {
        let (mut sw, mut sr) = open(link).await;
        let id = asked(world).await;
        answer(world, id, b"x");
        assert!(matches!(next(&mut sr).await, ToDevice::Snapshot { .. }));
        let epoch = world.fake.gate.lock().control().epoch();
        sw.send(&typing(epoch, 0, b"")).await.expect("input");
        assert!(matches!(
            next(&mut sr).await,
            ToDevice::InputAck { written: true, .. }
        ));
        let ToDevice::Control { holder, epoch, .. } = next(cr).await else {
            panic!("everyone hears who typed last")
        };
        assert!(matches!(holder, kriyon_remote::message::Holder::Device(_)));
        (sw, sr, epoch)
    }

    fn typing(epoch: Epoch, seen_seq: u64, bytes: &[u8]) -> FromDevice {
        FromDevice::Input {
            run: 1,
            epoch,
            seen_seq,
            bytes: bytes.to_vec(),
            write_id: 1,
        }
    }

    #[test]
    fn a_controller_in_control_types_and_every_device_hears_who_holds_it() {
        run(async {
            let world = world().await;
            let (_a, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (_b, _blink, _bcw, mut bcr) = device(&world, 4, Role::Viewer).await;
            let (mut sw, mut sr, epoch) = in_control(&world, &link, &mut cw, &mut cr).await;
            assert!(
                matches!(next(&mut bcr).await, ToDevice::Control { .. }),
                "the viewer hears too"
            );
            sw.send(&typing(epoch, 0, b"ls\r")).await.expect("input");
            assert_eq!(
                next(&mut sr).await,
                ToDevice::InputAck {
                    epoch,
                    written: true,
                    write_id: 1,
                }
            );
            assert_eq!(world.fake.typed.lock().as_slice(), b"ls\r");
        });
    }

    /// ADR-0063: the host typing takes nothing from a device.
    #[test]
    fn typing_right_after_the_host_typed_goes_in() {
        run(async {
            let world = world().await;
            let (_a, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (mut sw, mut sr, epoch) = in_control(&world, &link, &mut cw, &mut cr).await;
            // The person types at the host: the app's writer tells everyone.
            let took = world.fake.gate.lock().host_input(Instant::now());
            world.fake.tell(took.change);
            assert!(matches!(
                next(&mut cr).await,
                ToDevice::Control {
                    holder: kriyon_remote::message::Holder::Host,
                    ..
                }
            ));
            sw.send(&typing(epoch, 0, b"next")).await.expect("input");
            assert!(matches!(
                next(&mut sr).await,
                ToDevice::InputAck { written: true, .. }
            ));
            assert_eq!(world.fake.typed.lock().as_slice(), b"next");
        });
    }

    /// ADR-0063: two Controllers type in turn; each one's keys go in, with
    /// whatever epoch it last heard.
    #[test]
    fn two_controllers_typing_in_turn_both_go_in() {
        run(async {
            let world = world().await;
            let (_a, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (_b, blink, _bcw, mut bcr) = device(&world, 4, Role::Controller).await;
            let (mut sw, mut sr, epoch) = in_control(&world, &link, &mut cw, &mut cr).await;
            assert!(matches!(next(&mut bcr).await, ToDevice::Control { .. }));
            // The other phone types before this one's typing arrives.
            let (mut bsw, mut bsr) = open(&blink).await;
            let id = asked(&world).await;
            answer(&world, id, b"x");
            assert!(matches!(next(&mut bsr).await, ToDevice::Snapshot { .. }));
            bsw.send(&typing(epoch, 0, b"b")).await.expect("input");
            assert!(matches!(
                next(&mut bsr).await,
                ToDevice::InputAck { written: true, .. }
            ));
            let ToDevice::Control { epoch: newer, .. } = next(&mut cr).await else {
                panic!("who typed last is heard")
            };
            assert_ne!(newer, epoch, "a new typist bumps the epoch");
            sw.send(&typing(epoch, 0, b"a")).await.expect("input");
            assert!(matches!(
                next(&mut sr).await,
                ToDevice::InputAck { written: true, .. }
            ));
            assert_eq!(world.fake.typed.lock().as_slice(), b"ba");
        });
    }

    #[test]
    fn refusals_are_answered_at_a_limited_rate_and_recorded_without_their_payload() {
        run(async {
            let world = world().await;
            let (phone, _link, mut cw, mut cr) = device(&world, 3, Role::Viewer).await;
            // Unknown messages, each carrying something that must not be logged.
            let secret = b"do-not-log-me";
            let mut frame = vec![0, 0, 0, u8::try_from(secret.len() + 1).expect("short"), 120];
            frame.extend_from_slice(secret);
            for _ in 0..60 {
                cw.send_encoded(&frame).await.expect("sent");
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            let too_often = AuditEvent::RefusedTooOften { device: phone.id() };
            while !world.fake.recorded.lock().contains(&too_often) {
                assert!(Instant::now() < deadline, "never over the limit");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // The flood read through: then a heartbeat, behind every answer.
            tokio::time::sleep(Duration::from_millis(200)).await;
            world.serve.heartbeat(77);
            let mut refused = 0;
            loop {
                match next(&mut cr).await {
                    ToDevice::Refused { .. } => refused += 1,
                    ToDevice::Heartbeat { at: 77, .. } => break,
                    _ => {}
                }
            }
            assert_eq!(
                refused,
                kriyon_remote::link_policy::REFUSALS_PER_WINDOW,
                "the rest went unanswered"
            );
            let recorded = world.fake.recorded.lock().clone();
            let refusal = AuditEvent::Refused {
                device: phone.id(),
                reason: RefuseReason::UnknownMessage,
                stream: "control",
            };
            let limit = kriyon_remote::link_policy::REFUSALS_PER_WINDOW as usize;
            assert_eq!(
                recorded.iter().filter(|event| **event == refusal).count(),
                limit,
                "recorded up to the limit: {recorded:?}"
            );
            assert_eq!(recorded.len(), limit + 1, "and that it went over, once");
            let lines: String = recorded.iter().map(|event| event.line(0)).collect();
            assert!(!lines.contains("do-not-log-me"), "{lines}");
        });
    }

    #[test]
    fn telling_devices_of_a_change_of_control_never_calls_the_app() {
        // The writers tell this under a session's gate lock (in epoch
        // order): a call back into the app could take that lock again.
        run(async {
            let world = world().await;
            let (_a, _link, _cw, mut cr) = device(&world, 3, Role::Viewer).await;
            let change = kriyon_remote::control::Control::new(1)
                .device_typed([9; 32])
                .expect("a change");
            let before = world.fake.calls.load(std::sync::atomic::Ordering::Relaxed);
            world.serve.broadcast_control("s", change);
            assert_eq!(
                world.fake.calls.load(std::sync::atomic::Ordering::Relaxed),
                before,
                "no call back into the app"
            );
            assert!(matches!(next(&mut cr).await, ToDevice::Control { .. }));
        });
    }

    #[test]
    fn a_device_removed_while_typing_is_refused_at_once_before_its_link_closes() {
        run(async {
            let world = world().await;
            let (phone, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (mut sw, mut sr, epoch) = in_control(&world, &link, &mut cw, &mut cr).await;
            sw.send(&typing(epoch, 0, b"a")).await.expect("input");
            assert!(matches!(
                next(&mut sr).await,
                ToDevice::InputAck { written: true, .. }
            ));
            // Removed: its connection is still open, and says Controller.
            world.fake.paired.lock().remove(&phone.id());
            sw.send(&typing(epoch, 0, b"b")).await.expect("input");
            assert_eq!(
                next(&mut sr).await,
                ToDevice::WriteRefused {
                    write_id: 1,
                    reason: RefuseReason::NotPaired
                }
            );
            cw.send(&FromDevice::TakeControl {
                session_id: "s".into(),
            })
            .await
            .expect("take");
            assert!(matches!(
                next(&mut cr).await,
                ToDevice::Refused {
                    reason: RefuseReason::NotPaired
                }
            ));
            assert_eq!(world.fake.typed.lock().as_slice(), b"a", "nothing after");
        });
    }

    #[test]
    fn a_device_made_a_viewer_while_typing_is_refused_at_once() {
        run(async {
            let world = world().await;
            let (phone, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (mut sw, mut sr, epoch) = in_control(&world, &link, &mut cw, &mut cr).await;
            world.fake.paired.lock().insert(phone.id(), Role::Viewer);
            sw.send(&typing(epoch, 0, b"b")).await.expect("input");
            assert!(matches!(next(&mut sr).await, ToDevice::WriteRefused { .. }));
            assert_eq!(world.fake.typed.lock().as_slice(), b"", "nothing written");
        });
    }

    #[test]
    fn typing_from_before_a_dialog_appeared_is_refused() {
        run(async {
            let world = world().await;
            let (_a, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (mut sw, mut sr, epoch) = in_control(&world, &link, &mut cw, &mut cr).await;
            world.fake.gate.lock().set_dialog(Dialog {
                showing: true,
                changed_at_seq: Some(5),
            });
            sw.send(&typing(epoch, 3, b"1")).await.expect("input");
            assert_eq!(
                next(&mut sr).await,
                ToDevice::WriteRefused {
                    write_id: 1,
                    reason: RefuseReason::Stale
                }
            );
            assert_eq!(world.fake.typed.lock().as_slice(), b"");
        });
    }

    /// A device claiming it drew more than it was ever sent can't answer a
    /// dialog it never saw: its `seen_seq` counts only up to what it got.
    #[test]
    fn a_seen_seq_past_what_was_sent_is_held_to_what_was() {
        run(async {
            let world = world().await;
            let (_a, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (mut sw, mut sr, epoch) = in_control(&world, &link, &mut cw, &mut cr).await;
            world.fake.gate.lock().set_dialog(Dialog {
                showing: true,
                changed_at_seq: Some(5),
            });
            sw.send(&typing(epoch, u64::MAX, b"1"))
                .await
                .expect("input");
            assert_eq!(
                next(&mut sr).await,
                ToDevice::WriteRefused {
                    write_id: 1,
                    reason: RefuseReason::Stale
                }
            );
            assert_eq!(world.fake.typed.lock().as_slice(), b"");
        });
    }

    #[test]
    fn a_device_that_drops_gives_control_back_to_the_host() {
        run(async {
            let world = world().await;
            let (phone, link, mut cw, mut cr) = device(&world, 3, Role::Controller).await;
            let (_b, _blink, _bcw, mut bcr) = device(&world, 4, Role::Viewer).await;
            let _held = in_control(&world, &link, &mut cw, &mut cr).await;
            assert!(matches!(next(&mut bcr).await, ToDevice::Control { .. }));
            world.host.cut_off(&phone.id());
            assert!(matches!(
                next(&mut bcr).await,
                ToDevice::Control {
                    holder: kriyon_remote::message::Holder::Host,
                    ..
                }
            ));
        });
    }
}
