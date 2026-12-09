//! This computer as a [Remote device] of another [Host] (plan Step D):
//! pairing from an invite's text, staying connected to each paired host, its
//! sessions, and the session streams shown in a terminal.
//!
//! The protocol's decisions are `kriyon_remote::device_view`'s; this does the
//! IO, the same on the desktop and the phone. It keeps nothing itself: the
//! app stores paired hosts and keys (`HostEntry` in, `DeviceEvents` out).
//! Tested against a host in-process.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::device::{stay_connected_waking, Device, DeviceLink};
use crate::framed::{MessageReader, MessageWriter};
use crate::LinkError;
use iroh::EndpointAddr;
use kriyon_remote::codec::Decoded;
use kriyon_remote::device_view::{
    EntriesEvent, HostView, LinkFacts, LinkPath, LinkState, ReadableEntries, ScreenEvent,
    SessionScreen,
};
use kriyon_remote::history::{EarlierOutput, HistoryParts, HISTORY_MINOR, NEWEST_HISTORY_MINOR};
use kriyon_remote::link_policy::{CloseCode, HeartbeatWatch};
use kriyon_remote::message::{
    EndpointId, FromDevice, RefuseReason, RequestId, SessionId, SignInAnswer, ToDevice,
};
use kriyon_remote::pairing::PairingInvite;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;

/// How often a link checks its heartbeat and a lost screen asks again.
const TICK: Duration = Duration::from_secs(1);

/// How long a link that ended by itself waits for the host's close reason.
const HOST_CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Told when a host's link or view changes.
pub trait DeviceEvents: Send + Sync + 'static {
    fn host_changed(&self, host: EndpointId, link: &LinkFacts, view: &HostView);
}

/// Where one session's screen events go.
pub type ScreenSink = Arc<dyn Fn(ScreenEvent) + Send + Sync>;

/// Where an open session's screen goes, if anywhere: swapped in place when
/// the person turns the screen on or off, so the stream stays open.
type ScreenSlot = Arc<std::sync::Mutex<Option<ScreenSink>>>;

/// Where one session's [Readable view] events go.
pub type EntriesSink = Arc<dyn Fn(EntriesEvent) + Send + Sync>;

/// A session read as entries here, kept across links: a new link asks
/// from the highest entry it has. Its sink is swapped in place when a view
/// asks for the entries again (a reloaded page brings a new one).
struct Reading {
    sink: std::sync::Mutex<EntriesSink>,
    entries: std::sync::Mutex<ReadableEntries>,
}

impl Reading {
    fn new(sink: EntriesSink) -> Self {
        Self {
            sink: std::sync::Mutex::new(sink),
            entries: std::sync::Mutex::default(),
        }
    }

    fn tell(&self, event: EntriesEvent) {
        let sink = Arc::clone(
            &self
                .sink
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        sink(event);
    }

    /// The highest entry read so far: a new link asks from here.
    fn highest(&self) -> u64 {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .highest()
    }
}

/// How the person wants one session shown here: the one call that opens,
/// switches and closes it ([`DeviceRuntime::set_view`]).
pub enum SessionView {
    /// Open, its screen as `screen` says and its [Readable view] entries
    /// going to `entries` (or not read).
    Open {
        screen: ScreenView,
        entries: Option<EntriesSink>,
    },
    /// Not open here; the session keeps running on the host.
    Closed,
}

/// A session's screen, as a view asks for it.
pub enum ScreenView {
    /// No screen crosses the link.
    Off,
    /// A screen to `sink`, starting from a fresh snapshot: a terminal shown
    /// (again), or a page that loaded again and needs the whole screen.
    Fresh(ScreenSink),
    /// The screen as it is now, on or off: the view changes something else.
    Kept,
}

/// A session the person has open here: where its screen goes, and its
/// entries if they read them. Kept across links.
struct Wanted {
    screen: ScreenSlot,
    /// Counts the fresh screens asked for: each starts from a snapshot.
    fresh: u64,
    reading: Option<Arc<Reading>>,
    /// Its entries while not read (the terminal shows): read again, it asks
    /// from what it has, and the host sends only what changed.
    paused: Option<Arc<Reading>>,
}

impl Wanted {
    /// The fresh screen showing, or `None` with the screen off.
    fn screen_now(&self) -> Option<u64> {
        shown(&self.screen).is_some().then_some(self.fresh)
    }
}

/// What an open stream's host has been told, changed only under the
/// stream's writer lock so the last word it hears is the view's.
#[derive(Default)]
struct Told {
    /// The fresh screen it was asked for, or `None` for off.
    screen: Option<u64>,
    reading: Option<Arc<Reading>>,
}

/// An open stream's [`Reading`], once the person reads it; and a refusal
/// that came, with the screen off, before anyone read it, to tell the
/// reader when one comes.
#[derive(Default)]
struct ReadingState {
    read: Option<Arc<Reading>>,
    refused: Option<RefuseReason>,
}

type ReadingSlot = Arc<std::sync::Mutex<ReadingState>>;

/// A paired host, as the device keeps it.
#[derive(Clone, Debug)]
pub struct HostEntry {
    pub id: EndpointId,
    pub addr: EndpointAddr,
}

/// Why a device action couldn't happen.
#[derive(Debug, PartialEq, Eq)]
pub enum DeviceError {
    /// Not connected to that host now.
    NotConnected,
    /// That session isn't open here.
    NotOpen,
    /// Never returned since ADR-0063 (a Controller types without taking
    /// control); kept so the phone's bindings don't change.
    NoControl,
    /// The screen hasn't arrived yet: nothing to answer.
    NoScreen,
    /// A message was sent and the host never said how it went (the link
    /// went, or the wait ran out): it may have reached Claude, so it is
    /// not one to send again unseen.
    Unanswered,
    Link(String),
}

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConnected => f.write_str(
                "This device isn't connected to that computer now. Kriyon keeps trying.",
            ),
            Self::NotOpen => f.write_str("That session isn't open here. Open it again."),
            Self::NoControl => {
                f.write_str("This device doesn't have control of that session. Take control first.")
            }
            Self::NoScreen => {
                f.write_str("The screen hasn't come from that computer yet. Try again in a moment.")
            }
            Self::Unanswered => f.write_str(
                "That computer didn't say whether your message arrived. Look at the session before you send it again.",
            ),
            Self::Link(why) => f.write_str(why),
        }
    }
}

/// One pairing in progress: show `code`, then await `finish` for the host's
/// name. Store the host only when it succeeds.
pub struct DevicePairingStart {
    pub code: String,
    pub invite: PairingInvite,
    pub finish: crate::device::DevicePairing,
}

/// How long a link's last word is waited on before the link closes anyway:
/// a host that just went away never takes it.
const LAST_WORD_WAIT: Duration = Duration::from_secs(2);

/// How long the device waits on the host's heartbeat, and how often it
/// looks: the spec's timing, shortened only by tests
/// (`DeviceRuntime::with_timing`, behind `test-support`).
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Quiet this long and the host counts as lost.
    pub lost_after: Duration,
    /// How often the heartbeat is checked.
    pub tick: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            lost_after: kriyon_remote::link_policy::HEARTBEAT_LOST_AFTER,
            tick: TICK,
        }
    }
}

/// The device side, one per app.
#[derive(Default)]
pub struct DeviceRuntime {
    timing: Timing,
    device: Mutex<Option<Arc<Device>>>,
    hosts: Mutex<HashMap<EndpointId, Arc<HostConn>>>,
    wake: Arc<Notify>,
}

struct HostConn {
    /// Where the host is, and who hears about it: kept to dial it again
    /// from a rebuilt endpoint.
    entry: HostEntry,
    /// Where the host is dialed next: its entry's address, then where it
    /// last said it is (`Reachable`, ADR-0065).
    dial: std::sync::Mutex<EndpointAddr>,
    events: Arc<dyn DeviceEvents>,
    conn: Mutex<Conn>,
    task: std::sync::Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct Conn {
    state: Option<LinkState>,
    /// The path the link uses, while it is up.
    path: Option<LinkPath>,
    /// When the host was last heard from (Unix ms).
    last_seen_ms: Option<i64>,
    view: HostView,
    link: Option<Arc<DeviceLink>>,
    control: Option<Arc<Mutex<MessageWriter<FromDevice>>>>,
    sessions: HashMap<SessionId, OpenSession>,
    /// The sessions the person has open here, as they want them shown:
    /// opened again on each new link, so a reconnect redraws them.
    wanted: HashMap<SessionId, Wanted>,
    /// Sessions whose stream is opening now, one at a time so two opens (a
    /// reconnect's and the person's) never race to two streams; `true` once
    /// another open was asked meanwhile, which the open under way then does.
    opening: HashMap<SessionId, bool>,
    /// The number of the last view taken for each session: an older one,
    /// arriving late, changes nothing.
    views: HashMap<SessionId, u64>,
    /// Starts asked for and not yet answered: sent again, with the same
    /// request id, on every new link until the host answers.
    starting: HashMap<RequestId, PendingStart>,
    /// A [Shared sign-in] asked for and not yet answered.
    sign_in: Option<tokio::sync::oneshot::Sender<SignInAnswer>>,
    /// [Folder browsing] requests not yet answered, by request number. Not
    /// sent again: a link that ends drops them, and whoever waits hears so.
    folders: HashMap<u32, FolderWait>,
}

/// Where the host's answer to a [Folder browsing] request goes: its answer
/// message, or why it was refused.
type FolderWait = tokio::sync::oneshot::Sender<Result<ToDevice, RefuseReason>>;

struct PendingStart {
    message: FromDevice,
    answer: tokio::sync::oneshot::Sender<Result<SessionId, RefuseReason>>,
}

/// A start someone is waiting on; dropped, it is no longer asked for.
struct Waiting {
    conn: Arc<HostConn>,
    request_id: RequestId,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let conn = Arc::clone(&self.conn);
        let request_id = self.request_id;
        // An answer already took it; otherwise it goes now. Off this drop,
        // which can't wait for the lock.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                conn.conn.lock().await.starting.remove(&request_id);
            });
        }
    }
}

/// Why a session couldn't be started on a host, or a [Folder browsing]
/// request couldn't be answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The host refused it, or it failed there.
    Refused(RefuseReason),
    /// That host isn't paired here.
    NotConnected,
    /// This device stopped following the host before it answered.
    Gone,
}

impl StartError {
    /// What it means, in words a person reads.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Refused(reason) => kriyon_remote::device_view::refusal_words(reason),
            Self::NotConnected => "That computer isn't paired with this device.",
            Self::Gone => "This device stopped connecting to that computer.",
        }
    }
}

impl Conn {
    /// What this device knows of its link now.
    fn link_facts(&self) -> LinkFacts {
        LinkFacts {
            state: self.state.unwrap_or(LinkState::Connecting),
            path: self.path,
            last_seen_ms: self.last_seen_ms,
        }
    }
}

/// The time now, in Unix milliseconds.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// A request id no other start from this device has had: the time, and a
/// count for starts asked in the same instant.
fn fresh_request_id() -> RequestId {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(
        &u64::try_from(nanos & u128::from(u64::MAX))
            .unwrap_or(0)
            .to_be_bytes(),
    );
    id[8..].copy_from_slice(&count.to_be_bytes());
    id
}

struct OpenSession {
    writer: Arc<Mutex<MessageWriter<FromDevice>>>,
    screen: Arc<std::sync::Mutex<SessionScreen>>,
    reading: ReadingSlot,
    /// Who waits for the host's answer to a compose, if anyone.
    answer: AnswerSlot,
    /// Who waits for the session's earlier output, if anyone.
    history: HistorySlot,
    told: Arc<std::sync::Mutex<Told>>,
    reader: JoinHandle<()>,
}

/// Where the host's answers to composes go, by write id: whether each
/// reached the PTY, or why it was refused. Every compose still waiting has
/// its own place, so a second one sent before the first is answered doesn't
/// take the first's.
type AnswerSlot = Arc<std::sync::Mutex<HashMap<u32, AnswerTo>>>;

/// Told how a write went.
type AnswerTo = tokio::sync::oneshot::Sender<Result<bool, RefuseReason>>;

/// Where the session's earlier output goes, as its parts come: `None` when
/// they didn't join up.
type HistorySlot = Arc<std::sync::Mutex<Option<(HistoryParts, HistoryTo)>>>;
type HistoryTo = tokio::sync::oneshot::Sender<Option<EarlierOutput>>;

/// How long the earlier output (up to a few MiB, perhaps by relay) is
/// waited for.
const HISTORY_ANSWER_WAIT: Duration = Duration::from_secs(30);

/// A write id no other write from this device has had (never 0).
fn fresh_write_id() -> u32 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    loop {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// The answer slot, locked: poison is only another thread's panic, and the
/// slot is a plain value.
fn waiter(slot: &AnswerSlot) -> std::sync::MutexGuard<'_, HashMap<u32, AnswerTo>> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Have `to` told how write `write_id` went, when the host says.
fn wait_for_answer(slot: &AnswerSlot, write_id: u32, to: AnswerTo) {
    waiter(slot).insert(write_id, to);
}

/// How long a compose waits for the host's answer: it types the text, then
/// Enter after a beat.
const COMPOSE_ANSWER_WAIT: Duration = Duration::from_secs(15);

/// How a compose went, from the host's answer, `None` when none came. Only
/// an answer says the message was not sent: with none it may have reached
/// Claude ([`DeviceError::Unanswered`]).
fn compose_outcome(answer: Option<Result<bool, RefuseReason>>) -> Result<(), DeviceError> {
    match answer {
        Some(Ok(true)) => Ok(()),
        Some(Ok(false)) => Err(DeviceError::Link(
            "It didn't reach that computer's terminal.".into(),
        )),
        Some(Err(reason)) => Err(DeviceError::Link(
            kriyon_remote::device_view::refusal_words(reason).into(),
        )),
        None => Err(DeviceError::Unanswered),
    }
}

/// An open stream's parts, to tell its host without holding the host's lock.
#[derive(Clone)]
struct Stream {
    writer: Arc<Mutex<MessageWriter<FromDevice>>>,
    screen: Arc<std::sync::Mutex<SessionScreen>>,
    reading: ReadingSlot,
    told: Arc<std::sync::Mutex<Told>>,
}

impl OpenSession {
    fn stream(&self) -> Stream {
        Stream {
            writer: Arc::clone(&self.writer),
            screen: Arc::clone(&self.screen),
            reading: Arc::clone(&self.reading),
            told: Arc::clone(&self.told),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl DeviceRuntime {
    /// A device side that counts a host lost on other than the spec's
    /// timing: for tests that can't wait 20 s. Only with `test-support`:
    /// an app always runs on the spec's timing, [`Timing::default`].
    #[must_use]
    pub fn with_timing(timing: Timing) -> Self {
        Self {
            timing,
            ..Self::default()
        }
    }
}

impl DeviceRuntime {
    /// Dial from this device's one endpoint, which may also host. An
    /// endpoint rebuilt with the same key (a new relay pass) replaces the
    /// closed one it follows.
    pub async fn attach(&self, endpoint: iroh::Endpoint) -> Arc<Device> {
        let attached = {
            let mut device = self.device.lock().await;
            match device.as_ref() {
                Some(device) if device.id() == *endpoint.id().as_bytes() && !device.is_closed() => {
                    return Arc::clone(device);
                }
                _ => {
                    let attached = Arc::new(Device::from_endpoint(endpoint));
                    *device = Some(Arc::clone(&attached));
                    attached
                }
            }
        };
        // Hosts whose links went with the endpoint before come back on this one.
        for conn in self.unlinked().await {
            self.stay_linked(&conn, Arc::clone(&attached));
        }
        attached
    }

    /// Let go of the endpoint attached, if it was closed: it holds its port
    /// until its last clone goes, and a rebuilt one wants the same port. The
    /// links to hosts hold it too: they go, and come back at the next
    /// [`Self::attach`].
    pub async fn let_go_if_closed(&self) {
        {
            let mut device = self.device.lock().await;
            if !device.as_ref().is_some_and(|device| device.is_closed()) {
                return;
            }
            *device = None;
        }
        let conns: Vec<Arc<HostConn>> = self.hosts.lock().await.values().cloned().collect();
        for conn in conns {
            if let Some(task) = conn
                .task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                task.abort();
            }
            drop_link(&conn).await;
        }
    }

    /// The hosts with no task staying linked to them.
    async fn unlinked(&self) -> Vec<Arc<HostConn>> {
        let conns: Vec<Arc<HostConn>> = self.hosts.lock().await.values().cloned().collect();
        conns
            .into_iter()
            .filter(|conn| {
                conn.task
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_none()
            })
            .collect()
    }

    async fn attached(&self) -> Result<Arc<Device>, String> {
        self.device
            .lock()
            .await
            .clone()
            .ok_or_else(|| "remote access isn't ready".to_string())
    }

    /// Whether this computer is connected, or connecting, to any host.
    pub async fn in_use(&self) -> bool {
        !self.hosts.lock().await.is_empty()
    }

    async fn host(&self, host: &EndpointId) -> Result<Arc<HostConn>, DeviceError> {
        self.hosts
            .lock()
            .await
            .get(host)
            .cloned()
            .ok_or(DeviceError::NotConnected)
    }

    /// Pair with the host in an invite's text: once the host accepts the
    /// proof, the code to show comes back with the rest of the pairing.
    ///
    /// # Errors
    /// For text that isn't an invite, an unreachable host, or a refusal.
    pub async fn start_pairing(
        &self,
        invite_text: &str,
        device_name: &str,
    ) -> Result<DevicePairingStart, String> {
        let invite = PairingInvite::from_qr_text(invite_text.trim())
            .map_err(|_| "that isn't a Kriyon pairing code".to_string())?;
        let addr = crate::invite::host_addr(&invite).map_err(|e| e.to_string())?;
        let device = self.attached().await?;
        let finish = device
            .pair(addr, &invite.secret, device_name)
            .await
            .map_err(|e| e.to_string())?;
        Ok(DevicePairingStart {
            code: finish.code().to_string(),
            invite,
            finish,
        })
    }

    /// Pair with `host` through our relay, with no QR code ([Account
    /// pairing], ADR-0067): it must be on this device's relay account, and
    /// is reached through this device's own relay. The code to show comes
    /// back with the rest of the pairing; the invite it carries holds the
    /// host and the relay only (no secret: there was none).
    ///
    /// # Errors
    /// No relay on this device, an unreachable host, or a refusal.
    pub async fn start_account_pairing(
        &self,
        host: EndpointId,
        device_name: &str,
    ) -> Result<DevicePairingStart, String> {
        let device = self.attached().await?;
        let relay = device
            .own_relay()
            .ok_or("Turn our relay on to pair this way")?;
        let invite = PairingInvite {
            host_id: host,
            addrs: Vec::new(),
            relay_url: Some(relay.to_string()),
            secret: [0; 32],
        };
        let addr = crate::invite::host_addr(&invite).map_err(|e| e.to_string())?;
        let finish = device
            .pair_by_account(addr, device_name)
            .await
            .map_err(|e| e.to_string())?;
        Ok(DevicePairingStart {
            code: finish.code().to_string(),
            invite,
            finish,
        })
    }

    /// Stay connected to `host` until told to stop or the host removes this
    /// device. Does nothing if already connected or connecting.
    ///
    /// # Errors
    /// When no endpoint is attached.
    pub async fn connect(
        &self,
        host: HostEntry,
        events: Arc<dyn DeviceEvents>,
    ) -> Result<(), String> {
        let device = self.attached().await?;
        let mut hosts = self.hosts.lock().await;
        if hosts.contains_key(&host.id) {
            return Ok(());
        }
        let conn = Arc::new(HostConn {
            dial: std::sync::Mutex::new(host.addr.clone()),
            entry: host.clone(),
            events,
            conn: Mutex::new(Conn::default()),
            task: std::sync::Mutex::new(None),
        });
        hosts.insert(host.id, Arc::clone(&conn));
        drop(hosts);
        self.stay_linked(&conn, device);
        Ok(())
    }

    /// Keep `conn`'s host linked from `device`, in a task of its own.
    fn stay_linked(&self, conn: &Arc<HostConn>, device: Arc<Device>) {
        let wake = Arc::clone(&self.wake);
        let timing = self.timing;
        let staying = Arc::clone(conn);
        let task = tokio::spawn(async move {
            let host = staying.entry.clone();
            let events = Arc::clone(&staying.events);
            set_state(&staying, host.id, LinkState::Connecting, events.as_ref()).await;
            let dial = || {
                staying
                    .dial
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            };
            stay_connected_waking(&device, dial, &wake, |link| {
                run_link(
                    Arc::clone(&staying),
                    host.id,
                    Arc::clone(&events),
                    link,
                    timing,
                )
            })
            .await;
            // Only the host saying this device isn't paired ends it.
            {
                let mut c = staying.conn.lock().await;
                c.starting.clear();
                c.folders.clear();
            }
            set_state(&staying, host.id, LinkState::Removed, events.as_ref()).await;
        });
        let old = conn
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(task);
        if let Some(old) = old {
            old.abort();
        }
    }

    /// This device forgets `host`: while still linked, the host is told to
    /// forget this device's push token as the link's last word (it would go
    /// on waking a device that no longer lists it), then the link ends as
    /// [`Self::disconnect`]. A host that isn't linked now can't be told: its
    /// token runs out by itself, or goes when the device is removed there.
    pub async fn forget_host(&self, host: &EndpointId) {
        let control = match self.host(host).await {
            Ok(conn) => conn.conn.lock().await.control.clone(),
            Err(_) => None,
        };
        if let Some(control) = control {
            let mut control = control.lock().await;
            if control.send(&FromDevice::ForgetPushToken).await.is_ok() {
                // Closing at once could drop it: wait for the host to have it.
                let _ = tokio::time::timeout(LAST_WORD_WAIT, control.delivered()).await;
            }
        }
        self.disconnect(host).await;
    }

    /// Stop staying connected to `host`.
    pub async fn disconnect(&self, host: &EndpointId) {
        let Some(conn) = self.hosts.lock().await.remove(host) else {
            return;
        };
        if let Some(task) = conn
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
        drop_link(&conn).await;
        // Whoever waits on a start or a folder request hears it's gone.
        let mut c = conn.conn.lock().await;
        c.starting.clear();
        c.folders.clear();
    }

    /// How many starts on `host` wait for an answer.
    pub async fn waiting_starts(&self, host: &EndpointId) -> usize {
        match self.host(host).await {
            Ok(conn) => conn.conn.lock().await.starting.len(),
            Err(_) => 0,
        }
    }

    /// Start a session on `host` in project `project_id`, titled `title` or
    /// after the project: the new session's id, which the caller can open.
    /// Asked once; while the link is down it waits, and on every new link it
    /// is sent again with the same request id, so the host makes one
    /// session however often it is sent (spec §4).
    ///
    /// # Errors
    /// [`StartError`]: refused (with the host's reason), a host not paired
    /// here, or one this device stopped following before it answered.
    pub async fn start_session(
        &self,
        host: &EndpointId,
        project_id: &str,
        title: Option<String>,
    ) -> Result<SessionId, StartError> {
        let conn = self
            .host(host)
            .await
            .map_err(|_| StartError::NotConnected)?;
        let request_id = fresh_request_id();
        let message = FromDevice::StartSession {
            request_id,
            project_id: project_id.to_string(),
            title,
            worktree: false,
        };
        let (answer, answered) = tokio::sync::oneshot::channel();
        let control = {
            let mut c = conn.conn.lock().await;
            c.starting.insert(
                request_id,
                PendingStart {
                    message: message.clone(),
                    answer,
                },
            );
            c.control
                .clone()
                .filter(|_| c.state == Some(LinkState::Connected))
        };
        // If whoever asked stops waiting, the start goes with it: it is never
        // sent again on a later link.
        let _waiting = Waiting {
            conn: Arc::clone(&conn),
            request_id,
        };
        // Not connected now, or the send fails: the next link sends it.
        if let Some(control) = control {
            let _ = control.lock().await.send(&message).await;
        }
        match answered.await {
            Ok(Ok(session_id)) => Ok(session_id),
            Ok(Err(reason)) => Err(StartError::Refused(reason)),
            Err(_) => Err(StartError::Gone),
        }
    }

    /// Retry every waiting reconnect at once: the network changed, or the
    /// app came to the front.
    pub fn wake(&self) {
        self.wake.notify_waiters();
    }

    /// Show `session` on `host` as `view`: open it (its screen and its
    /// [Readable view] entries each on or off) or close it. Views are
    /// numbered by whoever asks, in the order asked: one older than the
    /// last taken (a call that arrived late) changes nothing.
    ///
    /// The view is kept and applied now if the link is up, and again on
    /// every link after, until closed. A link going down never fails it:
    /// the next link shows it.
    ///
    /// # Errors
    /// [`DeviceError::NotConnected`] for a host not paired here (closing a
    /// session there is no failure: nothing is open).
    pub async fn set_view(
        &self,
        host: &EndpointId,
        session: &str,
        seq: u64,
        view: SessionView,
    ) -> Result<(), DeviceError> {
        let conn = match self.host(host).await {
            Ok(conn) => conn,
            Err(_) if matches!(view, SessionView::Closed) => return Ok(()),
            Err(why) => return Err(why),
        };
        let gone = {
            let mut c = conn.conn.lock().await;
            if c.views.get(session).is_some_and(|last| *last >= seq) {
                return Ok(());
            }
            c.views.insert(session.to_string(), seq);
            match view {
                SessionView::Closed => {
                    c.wanted.remove(session);
                    c.sessions.remove(session)
                }
                SessionView::Open { screen, entries } => {
                    let wanted = c
                        .wanted
                        .entry(session.to_string())
                        .or_insert_with(|| Wanted {
                            screen: Arc::default(),
                            fresh: 0,
                            reading: None,
                            paused: None,
                        });
                    match screen {
                        ScreenView::Off => *shown(&wanted.screen) = None,
                        ScreenView::Fresh(sink) => {
                            *shown(&wanted.screen) = Some(sink);
                            wanted.fresh += 1;
                        }
                        ScreenView::Kept => {}
                    }
                    let kept = wanted.reading.take().or_else(|| wanted.paused.take());
                    wanted.reading = match (entries, kept) {
                        (Some(sink), Some(read)) => {
                            *read
                                .sink
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = sink;
                            Some(read)
                        }
                        (Some(sink), None) => Some(Arc::new(Reading::new(sink))),
                        (None, kept) => {
                            wanted.paused = kept;
                            None
                        }
                    };
                    None
                }
            }
        };
        match gone {
            Some(open) => let_go(open).await,
            None => show_wanted(&conn, session).await,
        }
        Ok(())
    }

    /// Ask for typing control of `session`.
    ///
    /// # Errors
    /// [`DeviceError::NotConnected`] or a link failure.
    pub async fn take_control(&self, host: &EndpointId, session: &str) -> Result<(), DeviceError> {
        self.send_control(
            host,
            &FromDevice::TakeControl {
                session_id: session.to_string(),
            },
        )
        .await
    }

    /// Give back typing control of `session`: the host holds it again.
    ///
    /// # Errors
    /// [`DeviceError::NotConnected`] or a link failure.
    pub async fn give_back(&self, host: &EndpointId, session: &str) -> Result<(), DeviceError> {
        self.send_control(
            host,
            &FromDevice::ReleaseControl {
                session_id: session.to_string(),
            },
        )
        .await
    }

    /// Send `message` on `host`'s control stream.
    async fn send_control(
        &self,
        host: &EndpointId,
        message: &FromDevice,
    ) -> Result<(), DeviceError> {
        let conn = self.host(host).await?;
        let control = conn
            .conn
            .lock()
            .await
            .control
            .clone()
            .ok_or(DeviceError::NotConnected)?;
        let sent = control.lock().await.send(message).await;
        sent.map_err(|e| DeviceError::Link(e.to_string()))
    }

    /// Whether any session is open here, on any host.
    pub async fn has_open_sessions(&self) -> bool {
        let conns: Vec<Arc<HostConn>> = self.hosts.lock().await.values().cloned().collect();
        for conn in conns {
            if !conn.conn.lock().await.wanted.is_empty() {
                return true;
            }
        }
        false
    }

    /// Dial from `endpoint` from now on (rebuilt with the same key, for a new
    /// relay pass): every host's link moves to it, and the sessions open here
    /// and the starts waiting are taken up again on the new link.
    pub async fn rebind(&self, endpoint: iroh::Endpoint) {
        let device = Arc::new(Device::from_endpoint(endpoint));
        *self.device.lock().await = Some(Arc::clone(&device));
        let conns: Vec<Arc<HostConn>> = self.hosts.lock().await.values().cloned().collect();
        for conn in conns {
            // The old link goes; what is wanted and waiting stays, and the
            // new link takes it up.
            drop_link(&conn).await;
            self.stay_linked(&conn, Arc::clone(&device));
        }
    }

    /// Where `host` is dialed next: where it last said it is (ADR-0065),
    /// else its entry's address. `None` for a host not connected to.
    pub async fn dial_addr(&self, host: &EndpointId) -> Option<EndpointAddr> {
        let conn = self.hosts.lock().await.get(host).cloned()?;
        let addr = conn
            .dial
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Some(addr)
    }

    /// The hosts connected now (welcomed, heartbeat coming).
    pub async fn connected_hosts(&self) -> Vec<EndpointId> {
        let hosts: Vec<(EndpointId, Arc<HostConn>)> = self
            .hosts
            .lock()
            .await
            .iter()
            .map(|(id, conn)| (*id, Arc::clone(conn)))
            .collect();
        let mut connected = Vec::new();
        for (id, conn) in hosts {
            if conn.conn.lock().await.state == Some(LinkState::Connected) {
                connected.push(id);
            }
        }
        connected
    }

    /// Give `host` this device's push token, sealed to the push sender's key
    /// `key_id` (spec section 10). It is sent again on every link.
    ///
    /// # Errors
    /// [`DeviceError::NotConnected`], or the link failed.
    pub async fn send_push_token(
        &self,
        host: &EndpointId,
        key_id: u32,
        sealed: Vec<u8>,
    ) -> Result<(), DeviceError> {
        self.send_control(host, &FromDevice::PushToken { key_id, sealed })
            .await
    }

    /// Ask `host` to sign this device in to our relay with the host's own
    /// account, approving `user_code` (this device's [Device sign-in] code;
    /// [Shared sign-in], ADR-0067), and wait for its answer. A host too old
    /// to know the ask, or a link that drops first, answers
    /// [`SignInAnswer::Unknown`]: sign in in the browser instead.
    ///
    /// # Errors
    /// [`DeviceError::NotConnected`], or the link failed.
    pub async fn ask_relay_sign_in(
        &self,
        host: &EndpointId,
        user_code: &str,
    ) -> Result<SignInAnswer, DeviceError> {
        let conn = self.host(host).await?;
        let (answer, answered) = tokio::sync::oneshot::channel();
        // A newer ask replaces an older one, which then hears nothing.
        conn.conn.lock().await.sign_in = Some(answer);
        self.send_control(
            host,
            &FromDevice::RelaySignInAsk {
                user_code: user_code.to_string(),
            },
        )
        .await?;
        Ok(answered.await.unwrap_or(SignInAnswer::Unknown))
    }

    /// The folders inside `path` on `host`, or inside its home folder for
    /// `None` ([Folder browsing], ADR-0068), once it answers.
    ///
    /// # Errors
    /// [`StartError`]: refused (`UnknownMessage` from a host too old to
    /// browse), not paired here, or the link ended before the answer.
    pub async fn list_folders(
        &self,
        host: &EndpointId,
        path: Option<String>,
    ) -> Result<kriyon_remote::message::FolderListing, StartError> {
        let answer = self
            .ask_folders(host, |request| FromDevice::ListFolders { request, path })
            .await?;
        match answer {
            ToDevice::Folders {
                path,
                folders,
                more,
                ..
            } => Ok(kriyon_remote::message::FolderListing {
                path,
                folders,
                more,
            }),
            _ => Err(StartError::Gone),
        }
    }

    /// Have `host` save its folder `path` as a project, or first make the
    /// one folder `new_folder` inside it and save that: the project's id
    /// (an existing project's when it is one already), once it answers.
    ///
    /// # Errors
    /// As [`Self::list_folders`].
    pub async fn add_project(
        &self,
        host: &EndpointId,
        path: &str,
        new_folder: Option<String>,
    ) -> Result<String, StartError> {
        let path = path.to_string();
        let answer = self
            .ask_folders(host, |request| FromDevice::AddProject {
                request,
                path,
                new_folder,
            })
            .await?;
        match answer {
            ToDevice::ProjectAdded { project_id, .. } => Ok(project_id),
            _ => Err(StartError::Gone),
        }
    }

    /// Send the [Folder browsing] request `ask` makes with a fresh request
    /// number, and wait for its answer on this link.
    async fn ask_folders(
        &self,
        host: &EndpointId,
        ask: impl FnOnce(u32) -> FromDevice,
    ) -> Result<ToDevice, StartError> {
        let conn = self
            .host(host)
            .await
            .map_err(|_| StartError::NotConnected)?;
        // Never 0 and rising, as a write's id.
        let request = fresh_write_id();
        let (answer, answered) = tokio::sync::oneshot::channel();
        let control = {
            let mut c = conn.conn.lock().await;
            let control = c
                .control
                .clone()
                .filter(|_| c.state == Some(LinkState::Connected))
                .ok_or(StartError::NotConnected)?;
            c.folders.insert(request, answer);
            control
        };
        if control.lock().await.send(&ask(request)).await.is_err() {
            conn.conn.lock().await.folders.remove(&request);
            return Err(StartError::Gone);
        }
        match answered.await {
            Ok(Ok(message)) => Ok(message),
            Ok(Err(reason)) => Err(StartError::Refused(reason)),
            Err(_) => Err(StartError::Gone),
        }
    }

    /// Have `host` forget this device's push token: its alerts are off.
    ///
    /// # Errors
    /// [`DeviceError::NotConnected`], or the link failed.
    pub async fn forget_push_token(&self, host: &EndpointId) -> Result<(), DeviceError> {
        self.send_control(host, &FromDevice::ForgetPushToken).await
    }

    /// Type `bytes` into `session`, which this device must control.
    ///
    /// # Errors
    /// [`DeviceError`]: not connected, not open, no control, no screen yet.
    pub async fn input(
        &self,
        host: &EndpointId,
        session: &str,
        bytes: Vec<u8>,
    ) -> Result<(), DeviceError> {
        let write_id = fresh_write_id();
        self.write(host, session, |screen, epoch| {
            screen.input(epoch, bytes, write_id)
        })
        .await
    }

    /// Tell the host this device's own size for `session`'s terminal: the
    /// session takes it once this device types, and keeps it until someone
    /// else does (ADR-0063). The host bounds it (80..=1000 columns).
    ///
    /// # Errors
    /// [`DeviceError`]: not connected, not open, or the screen hasn't come
    /// yet (`NoScreen`).
    pub async fn resize(
        &self,
        host: &EndpointId,
        session: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(), DeviceError> {
        let write_id = fresh_write_id();
        self.write(host, session, |screen, epoch| {
            screen.resize(epoch, cols, rows, write_id)
        })
        .await
    }

    /// Send `text` to Claude in `session` as the desktop's composer does
    /// (the host types it, then Enter), whether its screen is on or not:
    /// this device must control it. Refused while a dialog shows.
    ///
    /// # Errors
    /// [`DeviceError`]: not connected, not open, no control, the host
    /// hasn't named the session's run yet (`NoScreen`), or it refused. Each
    /// of those means the text was not sent. [`DeviceError::Unanswered`]
    /// does not: the host never said, and the text may have reached Claude.
    pub async fn compose(
        &self,
        host: &EndpointId,
        session: &str,
        text: String,
    ) -> Result<(), DeviceError> {
        let (told, answer) = tokio::sync::oneshot::channel();
        let slot = {
            let conn = self.host(host).await?;
            let c = conn.conn.lock().await;
            let open = c.sessions.get(session).ok_or(DeviceError::NotOpen)?;
            Arc::clone(&open.answer)
        };
        // Only its own answer counts: never one to typing in the terminal,
        // nor another compose's.
        let write_id = fresh_write_id();
        wait_for_answer(&slot, write_id, told);
        let sent = self
            .write(host, session, |screen, epoch| {
                screen.compose(epoch, text, write_id)
            })
            .await;
        if let Err(why) = sent {
            waiter(&slot).remove(&write_id);
            return Err(why);
        }
        let heard = tokio::time::timeout(COMPOSE_ANSWER_WAIT, answer).await;
        // Answered or not, it waits no longer.
        waiter(&slot).remove(&write_id);
        // No answer: the link went, or none came in time.
        compose_outcome(heard.ok().and_then(Result::ok))
    }

    /// Ask the host for the page of `session`'s [Readable view] entries
    /// just older than what is here (spec §6); it comes to the view's sink
    /// with the rest. Nothing is asked while a page is on its way, when
    /// there is nothing older, or from a host that doesn't page. Returns
    /// whether it asked.
    ///
    /// # Errors
    /// [`DeviceError`]: not connected, not open, or the link failed.
    pub async fn load_older(&self, host: &EndpointId, session: &str) -> Result<bool, DeviceError> {
        let conn = self.host(host).await?;
        let (writer, read) = {
            let c = conn.conn.lock().await;
            let open = c.sessions.get(session).ok_or(DeviceError::NotOpen)?;
            let read = slot(&open.reading).read.clone();
            (Arc::clone(&open.writer), read)
        };
        let Some(read) = read else {
            return Ok(false);
        };
        // Under the writer's lock, as `tell` asks for entries: no page is
        // asked on a stream before its entries are.
        let mut writer = writer.lock().await;
        let request = read
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .older_request();
        let Some(request) = request else {
            return Ok(false);
        };
        writer
            .send(&request)
            .await
            .map_err(|e| DeviceError::Link(e.to_string()))?;
        Ok(true)
    }

    /// The [Output history] of `session` ("Show earlier output", spec §6):
    /// the raw output that scrolled past, and the width to draw it at; with
    /// `newest`, its newest part alone and how much older output was left
    /// out (from a host that sends it so; an older one sends all). A newer
    /// ask takes the place of one still waiting.
    ///
    /// # Errors
    /// [`DeviceError`]: not connected, not open, a host too old to send it,
    /// or it didn't come (in words a person reads).
    pub async fn earlier_output(
        &self,
        host: &EndpointId,
        session: &str,
        newest: bool,
    ) -> Result<EarlierOutput, DeviceError> {
        let conn = self.host(host).await?;
        let (writer, slot, host_minor) = {
            let c = conn.conn.lock().await;
            let host_minor = c.view.protocol_minor.unwrap_or(0);
            if host_minor < HISTORY_MINOR {
                return Err(DeviceError::Link(
                    "That computer's Kriyon is too old to send earlier output. Update it, then try again."
                        .into(),
                ));
            }
            let open = c.sessions.get(session).ok_or(DeviceError::NotOpen)?;
            (
                Arc::clone(&open.writer),
                Arc::clone(&open.history),
                host_minor,
            )
        };
        let request = fresh_write_id();
        let (told, answer) = tokio::sync::oneshot::channel();
        *slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((HistoryParts::new(request), told));
        writer
            .lock()
            .await
            .send(&if newest && host_minor >= NEWEST_HISTORY_MINOR {
                FromDevice::RequestNewestHistory { request }
            } else {
                FromDevice::RequestHistory { request }
            })
            .await
            .map_err(|e| DeviceError::Link(e.to_string()))?;
        match tokio::time::timeout(HISTORY_ANSWER_WAIT, answer).await {
            Ok(Ok(Some(earlier))) => Ok(earlier),
            Ok(Ok(None)) => Err(DeviceError::Link(
                "The earlier output didn't come through whole. Try again.".into(),
            )),
            // The link went, a newer ask took its place, or no answer in time.
            Ok(Err(_)) | Err(_) => Err(DeviceError::Link(
                "That computer didn't send its earlier output.".into(),
            )),
        }
    }

    /// Send the write `make` makes from `session`'s screen state and the
    /// last epoch heard for it. No control to hold since ADR-0063: the host
    /// ignores the epoch and checks the role.
    async fn write(
        &self,
        host: &EndpointId,
        session: &str,
        make: impl FnOnce(&mut SessionScreen, kriyon_remote::message::Epoch) -> Option<FromDevice>,
    ) -> Result<(), DeviceError> {
        let conn = self.host(host).await?;
        let (writer, message) = {
            let c = conn.conn.lock().await;
            let epoch = c.view.control.get(session).map_or(
                kriyon_remote::message::Epoch {
                    host_boot_id: 0,
                    counter: 0,
                },
                |control| control.epoch,
            );
            let open = c.sessions.get(session).ok_or(DeviceError::NotOpen)?;
            let message = make(
                &mut open
                    .screen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                epoch,
            )
            .ok_or(DeviceError::NoScreen)?;
            (Arc::clone(&open.writer), message)
        };
        let sent = writer.lock().await.send(&message).await;
        sent.map_err(|e| DeviceError::Link(e.to_string()))
    }
}

/// Bring `session`'s stream to what the person wants: tell an open stream
/// what changed, or open one if the link is up. A stream that fails to
/// take it is let go and opened again; a link that is down shows it on the
/// next one.
async fn show_wanted(conn: &HostConn, session: &str) {
    let stream = conn
        .conn
        .lock()
        .await
        .sessions
        .get(session)
        .map(OpenSession::stream);
    let Some(stream) = stream else {
        open_once(conn, session).await;
        return;
    };
    if tell(conn, session, &stream).await.is_err() {
        // This stream is done (the host stopped it, or its link is going):
        // a fresh one, if the link is still up.
        let gone = {
            let mut c = conn.conn.lock().await;
            let same = c
                .sessions
                .get(session)
                .is_some_and(|open| Arc::ptr_eq(&open.writer, &stream.writer));
            if same {
                c.sessions.remove(session)
            } else {
                None
            }
        };
        if let Some(gone) = gone {
            let_go(gone).await;
        }
        open_once(conn, session).await;
    }
}

/// Tell an open stream's host what the person wants that it hasn't heard:
/// the screen on or off, the entries read or not. Under the stream's writer
/// lock, read from the view then, so the last word the host hears is the
/// view's, whatever order calls came in.
async fn tell(conn: &HostConn, session: &str, stream: &Stream) -> Result<(), LinkError> {
    let mut writer = stream.writer.lock().await;
    let (screen, read, host_minor) = {
        let c = conn.conn.lock().await;
        match c.wanted.get(session) {
            Some(wanted) => (
                wanted.screen_now(),
                wanted.reading.clone(),
                c.view.protocol_minor.unwrap_or(0),
            ),
            // Closed meanwhile: the close lets the stream go.
            None => return Ok(()),
        }
    };
    let (told_screen, told_read) = {
        let told = told(&stream.told);
        (told.screen, told.reading.clone())
    };
    // A fresh screen not yet asked for (even with one on: the host answers
    // `Screen { on }` with a snapshot), or the screen turned off.
    if screen != told_screen {
        if screen.is_some() {
            // A new screen follows from the snapshot coming; what was queued
            // before it is not drawn.
            if let Ok(fresh) = SessionScreen::for_host(host_minor) {
                *lock(&stream.screen) = fresh;
            }
        }
        let on = screen.is_some();
        writer.send(&FromDevice::Screen { on }).await?;
        told(&stream.told).screen = screen;
    }
    match (read, told_read) {
        (Some(read), Some(told)) if Arc::ptr_eq(&read, &told) => {}
        (Some(read), _) => {
            let refused = {
                let mut state = slot(&stream.reading);
                state.read = Some(Arc::clone(&read));
                state.refused.take()
            };
            if let Some(reason) = refused {
                read.tell(EntriesEvent::Refused(reason));
            }
            // Read before this stream: ask from what it has.
            let since = read.highest();
            read.entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .read_again(host_minor >= kriyon_remote::message::OLDER_ENTRIES_MINOR);
            writer.send(&FromDevice::RequestEntries { since }).await?;
            told(&stream.told).reading = Some(read);
        }
        (None, Some(_)) => {
            slot(&stream.reading).read = None;
            writer.send(&FromDevice::StopEntries).await?;
            told(&stream.told).reading = None;
        }
        (None, None) => {}
    }
    Ok(())
}

/// How many times one open tries before it leaves the session to the next
/// link or view: enough for a view that changes while it opens.
const OPEN_TRIES: u32 = 8;

/// Open `session`'s stream on the host's link, if the link is up, the
/// person still wants it and it has none; then tell it the view as it is by
/// then. One open at a time: one asked meanwhile is done by the open under
/// way, which goes round again for it.
async fn open_once(conn: &HostConn, session: &str) {
    {
        let mut c = conn.conn.lock().await;
        if let Some(again) = c.opening.get_mut(session) {
            *again = true;
            return;
        }
        c.opening.insert(session.to_string(), false);
    }
    let mut tries = 0;
    loop {
        let done = if tries < OPEN_TRIES {
            tries += 1;
            open_try(conn, session).await
        } else {
            true
        };
        let mut c = conn.conn.lock().await;
        if !done || c.opening.get(session) == Some(&true) && tries < OPEN_TRIES {
            c.opening.insert(session.to_string(), false);
            continue;
        }
        c.opening.remove(session);
        return;
    }
}

/// One go at opening `session`'s stream: whether it is done (open and told,
/// nothing to open, or a link that failed and is dialed again), or should
/// go again (the view or the link changed meanwhile, or the new stream
/// failed the view).
async fn open_try(conn: &HostConn, session: &str) -> bool {
    let target = {
        let c = conn.conn.lock().await;
        let link = c
            .link
            .clone()
            .filter(|_| c.state == Some(LinkState::Connected));
        let wanted = c
            .wanted
            .get(session)
            .map(|wanted| (Arc::clone(&wanted.screen), wanted.screen_now()));
        match (link, wanted) {
            (Some(link), Some(wanted)) if !c.sessions.contains_key(session) => Some((link, wanted)),
            _ => None,
        }
    };
    let Some((link, (screen, fresh))) = target else {
        return true;
    };
    match open_stream(conn, &link, session, &screen, fresh).await {
        Ok(Some(stream)) => {
            let Err(why) = tell(conn, session, &stream).await else {
                return true;
            };
            // Stopped at once (or its link is going): this stream is done.
            eprintln!("kriyon: remote session {session} stream ended: {why:?}");
            let gone = {
                let mut c = conn.conn.lock().await;
                let same = c
                    .sessions
                    .get(session)
                    .is_some_and(|open| Arc::ptr_eq(&open.writer, &stream.writer));
                if same {
                    c.sessions.remove(session)
                } else {
                    None
                }
            };
            if let Some(gone) = gone {
                let_go(gone).await;
            }
            false
        }
        // Not kept: the view or the link changed while it opened.
        Ok(None) => false,
        Err(why) => {
            // A session gone from the host is refused on its own stream; a
            // failed link is dialed again and opens it then. A link replaced
            // meanwhile is tried at once.
            eprintln!("kriyon: couldn't open remote session {session}: {why:?}");
            let replaced = conn
                .conn
                .lock()
                .await
                .link
                .as_ref()
                .is_some_and(|now| !Arc::ptr_eq(now, &link));
            !replaced
        }
    }
}

/// Open a stream for `session` on `link`, with the screen `fresh` (on, or
/// `None`: off). Kept only if the person still wants it with that screen
/// slot and `link` is still the host's link once it is open; otherwise let
/// go at once.
async fn open_stream(
    conn: &HostConn,
    link: &Arc<DeviceLink>,
    session: &str,
    shown_in: &ScreenSlot,
    fresh: Option<u64>,
) -> Result<Option<Stream>, DeviceError> {
    let link_err = |e: LinkError| DeviceError::Link(e.to_string());
    let (mut writer, reader) = link.open_stream().await.map_err(link_err)?;
    let screen_on = fresh.is_some();
    writer
        .send(&FromDevice::Open {
            session_id: session.to_string(),
            screen: screen_on,
        })
        .await
        .map_err(link_err)?;
    let host_minor = conn.conn.lock().await.view.protocol_minor.unwrap_or(0);
    let screen =
        SessionScreen::for_host(host_minor).map_err(|e| DeviceError::Link(format!("{e:?}")))?;
    let writer = Arc::new(Mutex::new(writer));
    let screen = Arc::new(std::sync::Mutex::new(screen));
    let reading: ReadingSlot = Arc::default();
    let answer: AnswerSlot = Arc::default();
    let history: HistorySlot = Arc::default();
    let reader = tokio::spawn(read_session(
        reader,
        Arc::clone(&writer),
        Arc::clone(&reading),
        Arc::clone(&screen),
        Arc::clone(shown_in),
        (Arc::clone(&answer), Arc::clone(&history)),
    ));
    let open = OpenSession {
        writer,
        screen,
        reading,
        answer,
        history,
        told: Arc::new(std::sync::Mutex::new(Told {
            screen: fresh,
            reading: None,
        })),
        reader,
    };
    let stream = open.stream();
    let mut c = conn.conn.lock().await;
    let still_wanted = c
        .wanted
        .get(session)
        .is_some_and(|wanted| Arc::ptr_eq(&wanted.screen, shown_in));
    let same_link = c.link.as_ref().is_some_and(|now| Arc::ptr_eq(now, link));
    if !(still_wanted && same_link) {
        drop(c);
        let_go(open).await;
        return Ok(None);
    }
    let gone = c.sessions.insert(session.to_string(), open);
    drop(c);
    if let Some(gone) = gone {
        let_go(gone).await;
    }
    Ok(Some(stream))
}

/// End a session stream here: the host stops sending it.
async fn let_go(open: OpenSession) {
    open.reader.abort();
    open.writer.lock().await.finish();
}

/// Open again, on a new link, every session the person has open here.
async fn reopen(conn: Arc<HostConn>) {
    let wanted: Vec<SessionId> = conn.conn.lock().await.wanted.keys().cloned().collect();
    for session in wanted {
        open_once(&conn, &session).await;
    }
}

/// Record `state` and tell the app.
async fn set_state(conn: &HostConn, host: EndpointId, state: LinkState, events: &dyn DeviceEvents) {
    let mut c = conn.conn.lock().await;
    c.state = Some(state);
    events.host_changed(host, &c.link_facts(), &c.view);
}

/// One link: say hello, follow the control stream and the heartbeat, and
/// tidy up when it ends. Returns whether it worked (welcomed) and the host's
/// close code.
async fn run_link(
    conn: Arc<HostConn>,
    host: EndpointId,
    events: Arc<dyn DeviceEvents>,
    link: DeviceLink,
    timing: Timing,
) -> (bool, Option<CloseCode>) {
    let link = Arc::new(link);
    let (welcomed, lost) = follow_control(&conn, host, events.as_ref(), &link, timing).await;
    {
        let mut c = conn.conn.lock().await;
        c.link = None;
        c.control = None;
        // Asked on this link only: whoever waits hears it's gone.
        c.folders.clear();
        c.sign_in = None;
        for (_, open) in c.sessions.drain() {
            open.reader.abort();
        }
        // The host gives back whatever this device held when the link
        // closes (spec §5): it must ask again on the next one.
        c.view.control.clear();
        if c.state != Some(LinkState::Lost) {
            c.state = Some(LinkState::Connecting);
        }
        c.path = None;
        events.host_changed(host, &c.link_facts(), &c.view);
    }
    // A link that ended by itself was most likely closed by the host: wait
    // for its reason (NotPaired stops this device for good) before hanging up.
    let code = if lost {
        link.close();
        link.closed().await
    } else if let Ok(code) = tokio::time::timeout(HOST_CLOSE_WAIT, link.closed()).await {
        code
    } else {
        link.close();
        link.closed().await
    };
    (welcomed, code)
}

/// Hand `message` to whoever waits on it here: a start's answer, a
/// [Folder browsing] request's, or a [Shared sign-in]'s (or a host too old
/// to know those asks: the only asks an `UnknownMessage` can be about while
/// one waits). Returns whether it was one of those.
fn answer_waiting(c: &mut Conn, message: &ToDevice) -> bool {
    let start = match message {
        ToDevice::StartResult {
            request_id,
            session_id,
        } => Some((*request_id, Ok(session_id.clone()))),
        ToDevice::StartRefused { request_id, reason } => Some((*request_id, Err(*reason))),
        _ => None,
    };
    if let Some((request_id, answer)) = start {
        if let Some(pending) = c.starting.remove(&request_id) {
            let _ = pending.answer.send(answer);
        }
        return true;
    }
    let folder = match message {
        ToDevice::Folders { request, .. } | ToDevice::ProjectAdded { request, .. } => {
            Some((*request, Ok(message.clone())))
        }
        ToDevice::FolderRefused { request, reason } => Some((*request, Err(*reason))),
        _ => None,
    };
    if let Some((request, answer)) = folder {
        if let Some(waiting) = c.folders.remove(&request) {
            let _ = waiting.send(answer);
        }
        return true;
    }
    // A host too old for [Folder browsing] knows a shared sign-in (older),
    // so its `UnknownMessage` is about the folder requests while any wait.
    if matches!(
        message,
        ToDevice::Refused {
            reason: RefuseReason::UnknownMessage
        }
    ) && !c.folders.is_empty()
    {
        for (_, waiting) in c.folders.drain() {
            let _ = waiting.send(Err(RefuseReason::UnknownMessage));
        }
        return true;
    }
    let signed = match message {
        ToDevice::RelaySignInAnswer { answer } => Some(*answer),
        ToDevice::Refused {
            reason: RefuseReason::UnknownMessage,
        } if c.sign_in.is_some() => Some(SignInAnswer::Unknown),
        _ => None,
    };
    if let Some(answer) = signed {
        if let Some(waiting) = c.sign_in.take() {
            let _ = waiting.send(answer);
        }
        return true;
    }
    false
}

/// Hello, then the control stream until it ends or the heartbeat is lost.
/// Returns whether the host welcomed this device, and whether the heartbeat
/// was lost.
async fn follow_control(
    conn: &Arc<HostConn>,
    host: EndpointId,
    events: &dyn DeviceEvents,
    link: &Arc<DeviceLink>,
    timing: Timing,
) -> (bool, bool) {
    let Ok((mut writer, mut reader)) = link.open_stream().await else {
        return (false, false);
    };
    let hello = FromDevice::Hello {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_minor: kriyon_remote::message::PROTOCOL_MINOR,
    };
    if writer.send(&hello).await.is_err() {
        return (false, false);
    }
    {
        let mut c = conn.conn.lock().await;
        c.link = Some(Arc::clone(link));
        c.control = Some(Arc::new(Mutex::new(writer)));
    }
    let mut watch = HeartbeatWatch::with_window(Instant::now(), timing.lost_after);
    let mut welcomed = false;
    let mut tick = tokio::time::interval(timing.tick);
    loop {
        tokio::select! {
            message = reader.next() => {
                let Ok(Some(Decoded::Message(message))) = message else {
                    match message {
                        Ok(Some(Decoded::Unknown { .. })) => continue,
                        _ => return (welcomed, false),
                    }
                };
                if matches!(message, ToDevice::Heartbeat { .. }) {
                    watch.beat(Instant::now());
                }
                let mut c = conn.conn.lock().await;
                c.last_seen_ms = Some(now_ms());
                if answer_waiting(&mut c, &message) {
                    continue;
                }
                let changed = c.view.apply(&message);
                if let (true, ToDevice::Reachable { addrs, relay_url }) = (changed, &message) {
                    // Dialed there from the next try on (ADR-0065).
                    if let Ok(addr) =
                        crate::invite::endpoint_addr(&host, addrs, relay_url.as_deref())
                    {
                        *conn
                            .dial
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = addr;
                    }
                }
                // This link's own Welcome: the view keeps the last link's.
                let now_connected = matches!(message, ToDevice::Welcome { .. })
                    && c.state != Some(LinkState::Connected);
                if now_connected {
                    c.state = Some(LinkState::Connected);
                    c.path = link.path();
                    welcomed = true;
                    // Redraw what the person had open before the link dropped.
                    tokio::spawn(reopen(Arc::clone(conn)));
                    // Starts not yet answered go again, as they were.
                    let unanswered: Vec<FromDevice> =
                        c.starting.values().map(|pending| pending.message.clone()).collect();
                    if let Some(control) = c.control.clone() {
                        tokio::spawn(async move {
                            let mut control = control.lock().await;
                            for message in unanswered {
                                if control.send(&message).await.is_err() {
                                    return;
                                }
                            }
                        });
                    }
                }
                if changed || now_connected {
                    events.host_changed(host, &c.link_facts(), &c.view);
                }
            }
            _ = tick.tick() => {
                if watch.lost(Instant::now()) {
                    // Typing goes off; the link is dropped and dialed again.
                    set_state(conn, host, LinkState::Lost, events).await;
                    return (welcomed, true);
                }
                // A path that changed (a relay gave way to a direct one,
                // say) is told; it is looked at each tick, cheaply.
                let path = link.path();
                let mut c = conn.conn.lock().await;
                if c.state == Some(LinkState::Connected) && c.path != path {
                    c.path = path;
                    events.host_changed(host, &c.link_facts(), &c.view);
                }
            }
        }
    }
}

fn shown(screen: &ScreenSlot) -> std::sync::MutexGuard<'_, Option<ScreenSink>> {
    screen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn slot(reading: &ReadingSlot) -> std::sync::MutexGuard<'_, ReadingState> {
    reading
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn told(told: &std::sync::Mutex<Told>) -> std::sync::MutexGuard<'_, Told> {
    told.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock(screen: &std::sync::Mutex<SessionScreen>) -> std::sync::MutexGuard<'_, SessionScreen> {
    screen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One session stream: draw what comes, ask again on a gap.
async fn read_session(
    mut reader: MessageReader<ToDevice>,
    writer: Arc<Mutex<MessageWriter<FromDevice>>>,
    reading: ReadingSlot,
    screen: Arc<std::sync::Mutex<SessionScreen>>,
    shown_in: ScreenSlot,
    (answer, history): (AnswerSlot, HistorySlot),
) {
    let mut tick = tokio::time::interval(TICK);
    loop {
        let resync = tokio::select! {
            message = reader.next() => {
                let message = match message {
                    Ok(Some(Decoded::Message(message))) => message,
                    Ok(Some(Decoded::Unknown { .. })) => continue,
                    _ => return,
                };
                if matches!(message, ToDevice::History { .. } | ToDevice::HistoryCut { .. }) {
                    take_history(&history, &message);
                    continue;
                }
                let read = slot(&reading).read.clone();
                if let Some(read) = read {
                    let event = read
                        .entries
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .apply(&message);
                    if let Some(event) = event {
                        read.tell(event);
                        continue;
                    }
                }
                let events = lock(&screen).on_message(message, Instant::now());
                // A compose waiting hears how its own write went.
                tell_answer(&answer, &events);
                // Screen off: nothing to show, nothing to ask for again; a
                // refusal of the stream (the session went) is told to the
                // readable view, if it is read. A write's refusal (a compose
                // while a dialog shows, say) is its own: the entries go on.
                let Some(sink) = shown(&shown_in).clone() else {
                    for event in &events {
                        if let ScreenEvent::Refused(reason) = event {
                            let read = {
                                let mut state = slot(&reading);
                                if state.read.is_none() {
                                    // Kept for the reader to come.
                                    state.refused = Some(*reason);
                                }
                                state.read.clone()
                            };
                            if let Some(read) = read {
                                read.tell(EntriesEvent::Refused(*reason));
                            }
                        }
                    }
                    continue;
                };
                let mut resync = false;
                for event in events {
                    if event == ScreenEvent::Resync {
                        resync = true;
                    } else {
                        sink(event);
                    }
                }
                resync
            }
            _ = tick.tick() => {
                shown(&shown_in).is_some() && lock(&screen).resync_due(Instant::now())
            }
        };
        if resync && writer.lock().await.send(&FromDevice::Resync).await.is_err() {
            return;
        }
    }
}

/// A part of the earlier output: joined to what came before it, and handed
/// to whoever waits once the last is in (or when the parts don't join up).
fn take_history(history: &HistorySlot, message: &ToDevice) {
    let mut waiting = history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let told = match waiting.as_mut().map(|(parts, _)| parts.add(message)) {
        None | Some(Ok(None)) => return,
        Some(Ok(Some(earlier))) => Some(earlier),
        Some(Err(_)) => None,
    };
    if let Some((_, to)) = waiting.take() {
        let _ = to.send(told);
    }
}

/// Tell each compose waiting in `answer` how its write went, when one of
/// `events` is its own answer: another write's (typing in the terminal)
/// never is.
fn tell_answer(answer: &AnswerSlot, events: &[ScreenEvent]) {
    for event in events {
        let told = match event {
            ScreenEvent::InputAck {
                written, write_id, ..
            } => (*write_id, Ok(*written)),
            ScreenEvent::WriteRefused { write_id, reason } => (*write_id, Err(*reason)),
            _ => continue,
        };
        if let Some(to) = waiter(answer).remove(&told.0) {
            let _ = to.send(told.1);
        }
    }
}

/// Close `conn`'s link and its open session streams: what is wanted and
/// waiting stays, for a new link to take up.
async fn drop_link(conn: &HostConn) {
    let mut c = conn.conn.lock().await;
    for (_, open) in c.sessions.drain() {
        open.reader.abort();
    }
    if let Some(link) = c.link.take() {
        link.close();
    }
    c.control = None;
}

/// One session's screen event as one frame on the webview's raw channel, so
/// a new screen and the output after it arrive in order: a kind byte, then
/// its fields. `None` for what the webview doesn't see (`Resync` is Rust's).
///
/// - `0` output: the bytes.
/// - `1` screen: cols (u16 BE), rows (u16 BE), skipped (0/1), the bytes.
/// - `2` receipt: written (0/1).
/// - `3` refused: the reason's number, then its words (UTF-8).
#[must_use]
pub fn screen_frame(event: &ScreenEvent) -> Option<Vec<u8>> {
    match event {
        ScreenEvent::Output(bytes) => Some([&[0][..], bytes].concat()),
        ScreenEvent::Screen {
            cols,
            rows,
            bytes,
            skipped,
        } => {
            let mut frame = vec![1];
            frame.extend_from_slice(&cols.to_be_bytes());
            frame.extend_from_slice(&rows.to_be_bytes());
            frame.push(u8::from(*skipped));
            frame.extend_from_slice(bytes);
            Some(frame)
        }
        ScreenEvent::InputAck { written, .. } => Some(vec![2, u8::from(*written)]),
        // Its words go with it, so the desktop and the phone say one thing.
        ScreenEvent::Refused(reason) | ScreenEvent::WriteRefused { reason, .. } => Some(
            [
                &[3, reason_number(*reason)][..],
                kriyon_remote::device_view::refusal_words(*reason).as_bytes(),
            ]
            .concat(),
        ),
        ScreenEvent::Resync => None,
    }
}

/// A refusal's number, as on the wire.
fn reason_number(reason: RefuseReason) -> u8 {
    match reason {
        RefuseReason::NotPaired => 0,
        RefuseReason::NoSuchSession => 1,
        RefuseReason::NotAllowed => 2,
        RefuseReason::NotInControl => 3,
        RefuseReason::Stale => 4,
        RefuseReason::OutOfRange => 5,
        RefuseReason::DialogOpen => 6,
        RefuseReason::FolderNotAllowed => 7,
        RefuseReason::UnknownMessage => 8,
        RefuseReason::TooOld { .. } => 9,
        RefuseReason::NoSuchProject => 10,
        RefuseReason::ScreenTooLarge => 11,
        RefuseReason::StartFailed => 12,
        RefuseReason::InputBoxInUse => 13,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use crate::host::{Accepted, Host};
    use crate::LinkConfig;
    use kriyon_core::session::SessionStatus;
    use kriyon_core::standing::StandingState;
    use kriyon_remote::compress::{compress, Kind};
    use kriyon_remote::message::{Epoch, Holder, RefuseReason, Role, SessionInfo};

    use super::*;
    use crate::test_support::{
        loopback, loopback_config, on_loopback, run, wait_until, MemoryPaired, RecordingEvents,
    };

    /// Wait until `rt` has `n` starts waiting on `host`.
    async fn until_waiting(rt: &DeviceRuntime, host: &EndpointId, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while rt.waiting_starts(host).await != n {
            assert!(Instant::now() < deadline, "never {n} starts waiting");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    const EPOCH: Epoch = Epoch {
        host_boot_id: 8,
        counter: 1,
    };
    const DEVICE_KEY: [u8; 32] = [2; 32];

    /// A device runtime on its own loopback endpoint; returns its id.
    async fn device_runtime() -> (DeviceRuntime, EndpointId) {
        let rt = DeviceRuntime::default();
        let me = on_loopback(&rt, DEVICE_KEY).await;
        (rt, me)
    }

    fn session() -> SessionInfo {
        SessionInfo {
            id: "s1".into(),
            title: "Fix login".into(),
            project_id: "p".into(),
            status: SessionStatus::Waiting,
            standing: StandingState::AwaitingInput,
            needs_you: true,
            dialog_open: false,
            last_change_ms: 0,
            question: None,
            activity: None,
            running_since_ms: None,
            turn_summary: None,
            question_asked_at: None,
            diff: None,
        }
    }

    /// A host in-process that answers the way the host side will: Welcome
    /// and a heartbeat on the control stream; a snapshot and two updates on
    /// a session stream; `InputAck` for input; `Control` for `TakeControl`.
    async fn fake_host(
        device_id: EndpointId,
        heartbeats: bool,
    ) -> (Arc<Host>, JoinHandle<Vec<FromDevice>>) {
        let paired = Arc::new(MemoryPaired::of([(device_id, Role::Controller)]));
        let host = Arc::new(
            Host::bind(&loopback_config(1), paired, 10)
                .await
                .expect("host binds"),
        );
        let serving = Arc::clone(&host);
        let task = tokio::spawn(async move {
            let Some(Accepted::Remote(link)) = serving.accept().await else {
                return Vec::new();
            };
            let mut heard = Vec::new();
            let (control_out, mut control_in) = link.accept_stream().await.expect("control");
            let control_out = Arc::new(Mutex::new(control_out));
            if let Ok(Some(Decoded::Message(hello))) = control_in.next().await {
                heard.push(hello);
            }
            control_out
                .lock()
                .await
                .send(&ToDevice::Welcome {
                    host_name: "Studio".into(),
                    protocol_minor: 0,
                    role: Role::Controller,
                    sessions: vec![session()],
                })
                .await
                .expect("welcome");
            if heartbeats {
                control_out
                    .lock()
                    .await
                    .send(&ToDevice::Heartbeat { seq: 1, at: 0 })
                    .await
                    .expect("beat");
            }
            let (mut out, mut incoming) = link.accept_stream().await.expect("session");
            if let Ok(Some(Decoded::Message(open))) = incoming.next().await {
                heard.push(open);
            }
            out.send(&ToDevice::Snapshot {
                run: 9,
                seq: 0,
                cols: 100,
                rows: 30,
                bytes: compress(Kind::Snapshot, b"screen").expect("packs"),
                skipped: false,
            })
            .await
            .expect("snapshot");
            for seq in 1..=2 {
                out.send(&ToDevice::Update {
                    run: 9,
                    seq,
                    bytes: compress(Kind::Update, format!("+{seq}").as_bytes()).expect("packs"),
                })
                .await
                .expect("update");
            }
            answer_control_and_input(
                &mut control_in,
                &control_out,
                &mut incoming,
                &mut out,
                device_id,
                &mut heard,
            )
            .await;
            heard
        });
        (host, task)
    }

    /// The fake host's answers to control and input, in whichever order they
    /// come, until the device has typed once.
    async fn answer_control_and_input(
        control_in: &mut MessageReader<FromDevice>,
        control_out: &Arc<Mutex<MessageWriter<ToDevice>>>,
        incoming: &mut MessageReader<FromDevice>,
        out: &mut MessageWriter<ToDevice>,
        device_id: EndpointId,
        heard: &mut Vec<FromDevice>,
    ) {
        loop {
            tokio::select! {
                message = control_in.next() => match message {
                    Ok(Some(Decoded::Message(take @ FromDevice::TakeControl { .. }))) => {
                        heard.push(take);
                        control_out.lock().await.send(&ToDevice::Control {
                            session_id: "s1".into(),
                            holder: Holder::Device(device_id),
                            epoch: EPOCH,
                        }).await.expect("control");
                    }
                    Ok(Some(_)) => {}
                    _ => break,
                },
                message = incoming.next() => match message {
                    Ok(Some(Decoded::Message(input @ FromDevice::Input { .. }))) => {
                        let FromDevice::Input { write_id, .. } = input else { unreachable!() };
                        heard.push(input);
                        out.send(&ToDevice::InputAck { epoch: EPOCH, written: true, write_id })
                            .await
                            .expect("ack");
                        // Stay up so the receipt arrives before the link goes.
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        return;
                    }
                    Ok(Some(Decoded::Message(resize @ FromDevice::Resize { .. }))) => {
                        heard.push(resize);
                    }
                    Ok(Some(_)) => {}
                    _ => break,
                },
            }
        }
    }

    fn entry(host: &Host) -> HostEntry {
        HostEntry {
            id: host.id(),
            addr: host.addr(),
        }
    }

    #[test]
    fn a_closed_endpoint_is_let_go_and_an_open_one_kept() {
        run(async {
            let (rt, _me) = device_runtime().await;
            rt.let_go_if_closed().await;
            assert!(rt.attached().await.is_ok(), "open: kept");
            let device = rt.attached().await.expect("attached");
            device.close().await;
            rt.let_go_if_closed().await;
            assert!(rt.attached().await.is_err(), "closed: let go");
        });
    }

    #[test]
    fn a_compose_hears_only_its_own_answer() {
        let answer: AnswerSlot = Arc::default();
        let (to, mut told) = tokio::sync::oneshot::channel();
        wait_for_answer(&answer, 5, to);
        // Typing in the terminal answered first: not the compose's.
        tell_answer(
            &answer,
            &[ScreenEvent::InputAck {
                epoch: EPOCH,
                written: true,
                write_id: 4,
            }],
        );
        assert!(told.try_recv().is_err(), "still waiting");
        tell_answer(
            &answer,
            &[ScreenEvent::WriteRefused {
                write_id: 5,
                reason: RefuseReason::DialogOpen,
            }],
        );
        assert_eq!(told.try_recv(), Ok(Err(RefuseReason::DialogOpen)));
    }

    #[test]
    fn a_compose_nobody_answered_is_not_called_unsent() {
        // No answer says nothing about the message: it may have arrived.
        assert_eq!(compose_outcome(None), Err(DeviceError::Unanswered));
        // An answer does: these never reached Claude.
        assert!(matches!(
            compose_outcome(Some(Ok(false))),
            Err(DeviceError::Link(_))
        ));
        assert!(matches!(
            compose_outcome(Some(Err(RefuseReason::DialogOpen))),
            Err(DeviceError::Link(_))
        ));
        assert_eq!(compose_outcome(Some(Ok(true))), Ok(()));
    }

    #[test]
    fn two_composes_each_hear_their_own_answer() {
        // A second message sent before the first is answered: both wait,
        // and neither takes the other's place.
        let answer: AnswerSlot = Arc::default();
        let (first, mut first_told) = tokio::sync::oneshot::channel();
        let (second, mut second_told) = tokio::sync::oneshot::channel();
        wait_for_answer(&answer, 5, first);
        wait_for_answer(&answer, 6, second);
        tell_answer(
            &answer,
            &[ScreenEvent::InputAck {
                epoch: EPOCH,
                written: true,
                write_id: 5,
            }],
        );
        assert_eq!(
            first_told.try_recv(),
            Ok(Ok(true)),
            "the first heard its own"
        );
        assert!(second_told.try_recv().is_err(), "the second still waits");
        tell_answer(
            &answer,
            &[ScreenEvent::InputAck {
                epoch: EPOCH,
                written: true,
                write_id: 6,
            }],
        );
        assert_eq!(second_told.try_recv(), Ok(Ok(true)));
        assert!(waiter(&answer).is_empty(), "nothing is kept once answered");
    }

    #[test]
    fn a_device_connects_says_hello_and_sees_the_hosts_sessions() {
        run(async {
            let (rt, me) = device_runtime().await;
            let (host, _serving) = fake_host(me, true).await;
            let seen = Arc::new(RecordingEvents::default());
            rt.connect(entry(&host), seen.clone())
                .await
                .expect("connects");
            wait_until("welcomed", || {
                seen.last()
                    .is_some_and(|(state, view)| state == LinkState::Connected && view.welcomed())
            })
            .await;
            let (_, view) = seen.last().expect("a view");
            assert_eq!(view.host_name.as_deref(), Some("Studio"));
            assert_eq!(view.sessions, vec![session()]);
            // Over loopback the link runs straight to the host.
            wait_until("its path", || {
                seen.facts()
                    .is_some_and(|facts| facts.path == Some(LinkPath::Direct))
            })
            .await;
            rt.disconnect(&host.id()).await;
        });
    }

    #[test]
    fn a_start_waiting_on_a_computer_that_is_forgotten_ends_gone() {
        run(async {
            let (rt, me) = device_runtime().await;
            // This fake host never answers a start.
            let (host, _serving) = fake_host(me, true).await;
            let rt = Arc::new(rt);
            rt.connect(entry(&host), Arc::new(RecordingEvents::default()))
                .await
                .expect("connects");
            let starting = {
                let rt = Arc::clone(&rt);
                let host = host.id();
                tokio::spawn(async move { rt.start_session(&host, "p", None).await })
            };
            until_waiting(&rt, &host.id(), 1).await;
            rt.disconnect(&host.id()).await;
            let ended = tokio::time::timeout(Duration::from_secs(5), starting)
                .await
                .expect("it ends")
                .expect("task");
            assert_eq!(ended, Err(StartError::Gone));
        });
    }

    #[test]
    fn a_start_its_asker_gave_up_on_is_never_sent_again() {
        run(async {
            let (rt, me) = device_runtime().await;
            let (host, _serving) = fake_host(me, true).await;
            let rt = Arc::new(rt);
            rt.connect(entry(&host), Arc::new(RecordingEvents::default()))
                .await
                .expect("connects");
            let starting = {
                let rt = Arc::clone(&rt);
                let host = host.id();
                tokio::spawn(async move { rt.start_session(&host, "p", None).await })
            };
            until_waiting(&rt, &host.id(), 1).await;
            starting.abort();
            until_waiting(&rt, &host.id(), 0).await;
            rt.disconnect(&host.id()).await;
        });
    }

    #[test]
    fn a_session_streams_its_screen_then_types() {
        run(async {
            let (rt, me) = device_runtime().await;
            let (host, serving) = fake_host(me, true).await;
            let seen = Arc::new(RecordingEvents::default());
            rt.connect(entry(&host), seen.clone())
                .await
                .expect("connects");
            wait_until("welcomed", || {
                seen.last().is_some_and(|(_, view)| view.welcomed())
            })
            .await;

            let events = Arc::new(StdMutex::new(Vec::new()));
            let sink_events = Arc::clone(&events);
            rt.set_view(
                &host.id(),
                "s1",
                1,
                SessionView::Open {
                    screen: ScreenView::Fresh(Arc::new(move |event| {
                        sink_events.lock().expect("lock").push(event);
                    })),
                    entries: None,
                },
            )
            .await
            .expect("opens");
            wait_until("screen and updates", || {
                events.lock().expect("lock").len() >= 3
            })
            .await;
            assert_eq!(
                events.lock().expect("lock")[..3],
                [
                    ScreenEvent::Screen {
                        cols: 100,
                        rows: 30,
                        bytes: b"screen".to_vec(),
                        skipped: false
                    },
                    ScreenEvent::Output(b"+1".to_vec()),
                    ScreenEvent::Output(b"+2".to_vec()),
                ]
            );

            // ADR-0063: a Controller types with nothing taken first, and
            // says its own size, which the session takes once it types.
            rt.resize(&host.id(), "s1", 90, 28).await.expect("sized");
            rt.input(&host.id(), "s1", b"y".to_vec())
                .await
                .expect("types");
            wait_until("receipt", || {
                events
                    .lock()
                    .expect("lock")
                    .iter()
                    .any(|event| matches!(event, ScreenEvent::InputAck { written: true, .. }))
            })
            .await;

            let heard = serving.await.expect("host task");
            assert!(heard.contains(&FromDevice::Open {
                session_id: "s1".into(),
                screen: true,
            }));
            assert!(heard.iter().any(|message| matches!(
                message,
                FromDevice::Input {
                    run: 9,
                    seen_seq: 2,
                    bytes,
                    write_id,
                    ..
                } if bytes == b"y" && *write_id != 0
            )));
            assert!(heard.iter().any(|message| matches!(
                message,
                FromDevice::Resize {
                    run: 9,
                    cols: 90,
                    rows: 28,
                    write_id,
                    ..
                } if *write_id != 0
            )));
            rt.disconnect(&host.id()).await;
        });
    }

    #[test]
    fn closing_a_session_of_a_host_not_paired_here_is_no_failure() {
        run(async {
            let rt = DeviceRuntime::default();
            assert_eq!(
                rt.set_view(&[9; 32], "s1", 1, SessionView::Closed).await,
                Ok(())
            );
        });
    }

    #[test]
    fn a_view_of_a_host_not_paired_here_is_refused() {
        run(async {
            let rt = DeviceRuntime::default();
            let sink: ScreenSink = Arc::new(|_| {});
            let view = SessionView::Open {
                screen: ScreenView::Fresh(sink),
                entries: None,
            };
            assert_eq!(
                rt.set_view(&[9; 32], "s1", 1, view).await,
                Err(DeviceError::NotConnected)
            );
        });
    }

    #[test]
    fn a_removed_device_hears_it_and_stops() {
        run(async {
            let (rt, _me) = device_runtime().await;
            // A host that never paired this device.
            let (host, _serving) = fake_host([7; 32], true).await;
            let seen = Arc::new(RecordingEvents::default());
            rt.connect(entry(&host), seen.clone())
                .await
                .expect("connects");
            wait_until("removed", || {
                seen.last()
                    .is_some_and(|(state, _)| state == LinkState::Removed)
            })
            .await;
        });
    }

    #[test]
    fn screen_frames_carry_their_kind_first() {
        assert_eq!(
            screen_frame(&ScreenEvent::Output(b"ab".to_vec())),
            Some(vec![0, b'a', b'b'])
        );
        assert_eq!(
            screen_frame(&ScreenEvent::Screen {
                cols: 300,
                rows: 2,
                bytes: b"x".to_vec(),
                skipped: true
            }),
            Some(vec![1, 1, 44, 0, 2, 1, b'x'])
        );
        assert_eq!(
            screen_frame(&ScreenEvent::InputAck {
                epoch: EPOCH,
                written: false,
                write_id: 1,
            }),
            Some(vec![2, 0])
        );
        assert_eq!(
            screen_frame(&ScreenEvent::Refused(RefuseReason::Stale)),
            Some(
                [
                    &[3, 4][..],
                    b"The screen changed before that arrived. Look again, then try again."
                ]
                .concat()
            )
        );
        assert_eq!(screen_frame(&ScreenEvent::Resync), None);
    }

    #[test]
    fn a_push_token_reaches_the_host_on_its_control_stream() {
        run(async {
            let (rt, me) = device_runtime().await;
            let paired = Arc::new(MemoryPaired::of([(me, Role::Viewer)]));
            let host = Arc::new(
                Host::bind(&loopback_config(1), paired, 10)
                    .await
                    .expect("host binds"),
            );
            let serving = Arc::clone(&host);
            let heard = tokio::spawn(async move {
                let Some(Accepted::Remote(link)) = serving.accept().await else {
                    panic!("a paired device");
                };
                let (mut out, mut control) = link.accept_stream().await.expect("control");
                let _hello = control.next().await;
                out.send(&ToDevice::Welcome {
                    host_name: "Studio".into(),
                    protocol_minor: 0,
                    role: Role::Viewer,
                    sessions: vec![],
                })
                .await
                .expect("welcome");
                control.next().await
            });
            let seen = Arc::new(RecordingEvents::default());
            rt.connect(
                HostEntry {
                    id: host.id(),
                    addr: host.addr(),
                },
                Arc::clone(&seen) as Arc<dyn DeviceEvents>,
            )
            .await
            .expect("connects");
            wait_until("welcome", || {
                seen.last()
                    .is_some_and(|(state, _)| state == LinkState::Connected)
            })
            .await;
            assert_eq!(rt.connected_hosts().await, vec![host.id()]);
            rt.send_push_token(&host.id(), 7, vec![1, 2, 3])
                .await
                .expect("sent");
            let heard = tokio::time::timeout(Duration::from_secs(10), heard)
                .await
                .expect("in time")
                .expect("host task");
            assert!(matches!(
                heard,
                Ok(Some(Decoded::Message(FromDevice::PushToken { key_id: 7, ref sealed }))) if sealed == &[1, 2, 3]
            ));
            rt.disconnect(&host.id()).await;
            assert_eq!(rt.connected_hosts().await, Vec::<EndpointId>::new());
        });
    }

    /// A host that welcomes the device, reads one control message, and
    /// answers it with `answer`.
    async fn sign_in_host(
        answer: ToDevice,
    ) -> (
        DeviceRuntime,
        EndpointId,
        tokio::task::JoinHandle<Option<FromDevice>>,
    ) {
        one_ask_host(move |_| answer).await
    }

    /// A host that welcomes the device, reads one control message, and
    /// answers it with what `answer` makes of it.
    async fn one_ask_host(
        answer: impl FnOnce(Option<&FromDevice>) -> ToDevice + Send + 'static,
    ) -> (
        DeviceRuntime,
        EndpointId,
        tokio::task::JoinHandle<Option<FromDevice>>,
    ) {
        let (rt, me) = device_runtime().await;
        let paired = Arc::new(MemoryPaired::of([(me, Role::Controller)]));
        let host = Arc::new(
            Host::bind(&loopback_config(1), paired, 10)
                .await
                .expect("host binds"),
        );
        let serving = Arc::clone(&host);
        let heard = tokio::spawn(async move {
            let Some(Accepted::Remote(link)) = serving.accept().await else {
                panic!("a paired device");
            };
            let (mut out, mut control) = link.accept_stream().await.expect("control");
            let _hello = control.next().await;
            out.send(&ToDevice::Welcome {
                host_name: "Studio".into(),
                protocol_minor: 0,
                role: Role::Controller,
                sessions: vec![],
            })
            .await
            .expect("welcome");
            let asked = match control.next().await {
                Ok(Some(Decoded::Message(message))) => Some(message),
                _ => None,
            };
            out.send(&answer(asked.as_ref())).await.expect("answer");
            // Keep the link up until the device heard it.
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(serving);
            asked
        });
        let seen = Arc::new(RecordingEvents::default());
        rt.connect(
            HostEntry {
                id: host.id(),
                addr: host.addr(),
            },
            Arc::clone(&seen) as Arc<dyn DeviceEvents>,
        )
        .await
        .expect("connects");
        wait_until("welcome", || {
            seen.last()
                .is_some_and(|(state, _)| state == LinkState::Connected)
        })
        .await;
        (rt, host.id(), heard)
    }

    #[test]
    fn a_device_asks_its_host_to_sign_it_in_and_hears_the_answer() {
        use kriyon_remote::message::SignInAnswer;
        run(async {
            let (rt, host, heard) = sign_in_host(ToDevice::RelaySignInAnswer {
                answer: SignInAnswer::Approved,
            })
            .await;
            let answer = rt
                .ask_relay_sign_in(&host, "ABCD1234")
                .await
                .expect("asked");
            assert_eq!(answer, SignInAnswer::Approved);
            assert_eq!(
                heard.await.expect("host task"),
                Some(FromDevice::RelaySignInAsk {
                    user_code: "ABCD1234".into()
                })
            );
        });
    }

    #[test]
    fn a_host_too_old_for_a_shared_sign_in_reads_as_unknown() {
        use kriyon_remote::message::SignInAnswer;
        run(async {
            let (rt, host, _heard) = sign_in_host(ToDevice::Refused {
                reason: RefuseReason::UnknownMessage,
            })
            .await;
            assert_eq!(
                rt.ask_relay_sign_in(&host, "ABCD1234").await,
                Ok(SignInAnswer::Unknown),
                "sign in in the browser instead"
            );
        });
    }

    #[test]
    fn a_shared_sign_in_asked_on_a_link_that_drops_reads_as_unknown() {
        use kriyon_remote::message::SignInAnswer;
        run(async {
            // The host says something else, never its answer, and goes.
            let (rt, host, _heard) = sign_in_host(ToDevice::SessionList { sessions: vec![] }).await;
            // (The device sees a link is lost after 20 seconds of silence.)
            let answer = tokio::time::timeout(
                Duration::from_secs(60),
                rt.ask_relay_sign_in(&host, "ABCD1234"),
            )
            .await
            .expect("the ask ends with the link, not never");
            assert_eq!(answer, Ok(SignInAnswer::Unknown));
        });
    }

    /// The request number the host answers is the one the device asked with.
    fn request_of(asked: Option<&FromDevice>) -> u32 {
        match asked {
            Some(
                FromDevice::ListFolders { request, .. } | FromDevice::AddProject { request, .. },
            ) => *request,
            other => panic!("not a folder request: {other:?}"),
        }
    }

    #[test]
    fn a_device_lists_a_hosts_folders_and_hears_them() {
        use kriyon_remote::message::FolderInfo;
        run(async {
            let (rt, host, heard) = one_ask_host(|asked| ToDevice::Folders {
                request: request_of(asked),
                path: "/Users/me".into(),
                folders: vec![FolderInfo {
                    name: "app".into(),
                    is_git: true,
                    is_project: false,
                }],
                more: true,
            })
            .await;
            let listing = rt.list_folders(&host, None).await.expect("listed");
            assert_eq!(listing.path, "/Users/me");
            assert_eq!(listing.folders.len(), 1);
            assert!(listing.more);
            assert!(matches!(
                heard.await.expect("host task"),
                Some(FromDevice::ListFolders { path: None, .. })
            ));
        });
    }

    #[test]
    fn a_device_adds_a_project_and_hears_its_id_or_why_not() {
        run(async {
            let (rt, host, _heard) = one_ask_host(|asked| ToDevice::ProjectAdded {
                request: request_of(asked),
                project_id: "/Users/me/app".into(),
            })
            .await;
            assert_eq!(
                rt.add_project(&host, "/Users/me", Some("app".into())).await,
                Ok("/Users/me/app".to_string())
            );
            let (rt, host, _heard) = one_ask_host(|asked| ToDevice::FolderRefused {
                request: request_of(asked),
                reason: RefuseReason::FolderNotAllowed,
            })
            .await;
            assert_eq!(
                rt.add_project(&host, "/etc", None).await,
                Err(StartError::Refused(RefuseReason::FolderNotAllowed))
            );
        });
    }

    #[test]
    fn a_host_too_old_to_browse_folders_says_so() {
        run(async {
            let (rt, host, _heard) = sign_in_host(ToDevice::Refused {
                reason: RefuseReason::UnknownMessage,
            })
            .await;
            assert_eq!(
                rt.list_folders(&host, None).await.map(|_| ()),
                Err(StartError::Refused(RefuseReason::UnknownMessage)),
                "the phone hides its folder picker"
            );
        });
    }

    #[test]
    fn an_endpoint_bound_again_with_the_same_key_replaces_the_closed_one() {
        run(async {
            let rt = DeviceRuntime::default();
            let bind = || async {
                crate::endpoint::bind(
                    &LinkConfig {
                        bind: loopback(),
                        ..LinkConfig::new(DEVICE_KEY)
                    },
                    Vec::new(),
                )
                .await
                .expect("binds")
            };
            let first = bind().await;
            let attached = rt.attach(first.clone()).await;
            assert!(
                Arc::ptr_eq(&attached, &rt.attach(first.clone()).await),
                "the same one"
            );
            // Rebuilt (a new relay pass): the old endpoint closes, a new one
            // with the same key comes.
            first.close().await;
            let second = bind().await;
            let replaced = rt.attach(second.clone()).await;
            assert!(
                !Arc::ptr_eq(&attached, &replaced),
                "the new endpoint is used"
            );
            assert!(!replaced.is_closed());
        });
    }

    /// The desktop rebuilds its one endpoint on a fixed port (a new relay
    /// pass, the relay turned on): the links to the hosts it is connected
    /// to must let go of the closed one, or the new endpoint can't have the
    /// port its own paired devices dial.
    #[test]
    fn a_closed_endpoint_lets_go_of_its_port_and_the_hosts_come_back_on_the_new_one() {
        run(async {
            let rt = DeviceRuntime::default();
            let port = std::net::UdpSocket::bind("127.0.0.1:0")
                .and_then(|socket| socket.local_addr())
                .expect("a free port")
                .port();
            let config = LinkConfig {
                bind: std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                ..LinkConfig::new(DEVICE_KEY)
            };
            let first = crate::endpoint::bind(&config, Vec::new())
                .await
                .expect("binds");
            let me = *first.id().as_bytes();
            rt.attach(first.clone()).await;
            let paired = Arc::new(MemoryPaired::of([(me, Role::Controller)]));
            let host = Arc::new(
                Host::bind(&loopback_config(1), paired, 10)
                    .await
                    .expect("host binds"),
            );
            // Each link: welcome, then hold it; say each one came.
            let (linked_in, mut linked) = tokio::sync::mpsc::unbounded_channel();
            let serving = Arc::clone(&host);
            tokio::spawn(async move {
                while let Some(accepted) = serving.accept().await {
                    let Accepted::Remote(link) = accepted else {
                        continue;
                    };
                    let linked_in = linked_in.clone();
                    tokio::spawn(async move {
                        let (mut out, mut control) = link.accept_stream().await.expect("control");
                        let _hello = control.next().await;
                        out.send(&ToDevice::Welcome {
                            host_name: "Studio".into(),
                            protocol_minor: 0,
                            role: Role::Controller,
                            sessions: vec![session()],
                        })
                        .await
                        .expect("welcome");
                        let _ = linked_in.send(());
                        link.closed().await;
                    });
                }
            });
            let seen = Arc::new(RecordingEvents::default());
            rt.connect(
                HostEntry {
                    id: host.id(),
                    addr: host.addr(),
                },
                Arc::clone(&seen) as Arc<dyn DeviceEvents>,
            )
            .await
            .expect("connects");
            tokio::time::timeout(Duration::from_secs(10), linked.recv())
                .await
                .expect("linked in time");
            // Rebuilt: the old endpoint closes; the app lets go of it.
            first.close().await;
            drop(first);
            rt.let_go_if_closed().await;
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let second = loop {
                match crate::endpoint::bind(&config, Vec::new()).await {
                    Ok(endpoint) => break endpoint,
                    Err(why) => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "the port stayed taken: {why:?}"
                        );
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            };
            rt.attach(second).await;
            tokio::time::timeout(Duration::from_secs(10), linked.recv())
                .await
                .expect("the host is linked again on the new endpoint");
        });
    }

    #[test]
    fn rebinding_keeps_each_hosts_open_sessions_on_the_new_endpoint() {
        run(async {
            let (rt, me) = device_runtime().await;
            let paired = Arc::new(MemoryPaired::of([(me, Role::Controller)]));
            let host = Arc::new(
                Host::bind(&loopback_config(1), paired, 10)
                    .await
                    .expect("host binds"),
            );
            // Each link: welcome, then hear which session is opened.
            let (opened_in, mut opened) = tokio::sync::mpsc::unbounded_channel();
            let serving = Arc::clone(&host);
            tokio::spawn(async move {
                while let Some(accepted) = serving.accept().await {
                    let Accepted::Remote(link) = accepted else {
                        continue;
                    };
                    let opened_in = opened_in.clone();
                    tokio::spawn(async move {
                        let (mut out, mut control) = link.accept_stream().await.expect("control");
                        let _hello = control.next().await;
                        out.send(&ToDevice::Welcome {
                            host_name: "Studio".into(),
                            protocol_minor: 0,
                            role: Role::Controller,
                            sessions: vec![session()],
                        })
                        .await
                        .expect("welcome");
                        let (_out, mut incoming) = link.accept_stream().await.expect("session");
                        if let Ok(Some(Decoded::Message(FromDevice::Open { session_id, .. }))) =
                            incoming.next().await
                        {
                            let _ = opened_in.send(session_id);
                        }
                        link.closed().await;
                    });
                }
            });
            let seen = Arc::new(RecordingEvents::default());
            rt.connect(
                HostEntry {
                    id: host.id(),
                    addr: host.addr(),
                },
                Arc::clone(&seen) as Arc<dyn DeviceEvents>,
            )
            .await
            .expect("connects");
            wait_until("welcome", || {
                seen.last()
                    .is_some_and(|(state, _)| state == LinkState::Connected)
            })
            .await;
            assert!(!rt.has_open_sessions().await);
            let sink: ScreenSink = Arc::new(|_| {});
            let view = SessionView::Open {
                screen: ScreenView::Fresh(sink),
                entries: None,
            };
            rt.set_view(&host.id(), "s", 1, view).await.expect("opens");
            assert!(rt.has_open_sessions().await);
            let first = tokio::time::timeout(Duration::from_secs(10), opened.recv())
                .await
                .expect("in time");
            assert_eq!(first.as_deref(), Some("s"));
            // A new endpoint with the same key (a new relay pass).
            let fresh = crate::endpoint::bind(
                &LinkConfig {
                    bind: loopback(),
                    ..LinkConfig::new(DEVICE_KEY)
                },
                Vec::new(),
            )
            .await
            .expect("binds");
            rt.rebind(fresh).await;
            let again = tokio::time::timeout(Duration::from_secs(10), opened.recv())
                .await
                .expect("opened again in time");
            assert_eq!(again.as_deref(), Some("s"), "the session comes back");
            assert!(rt.has_open_sessions().await);
            rt.set_view(&host.id(), "s", 2, SessionView::Closed)
                .await
                .expect("closes");
            assert!(!rt.has_open_sessions().await);
        });
    }
}
