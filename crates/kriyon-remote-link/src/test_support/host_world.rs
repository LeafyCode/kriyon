//! Test support for the remote tests: the app faked behind [`ServeHost`]
//! with one live session "s" whose daemon is the test, a real host endpoint
//! serving it, and paired devices that dial it.

// Test fakes: an `expect` failing is the test failing, which is what a
// panic here means; documenting each would only repeat that.
#![allow(clippy::missing_panics_doc)]

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::device::{Device, DeviceLink};
use crate::endpoint::LinkConfig;
use crate::framed::{MessageReader, MessageWriter};
use crate::host::{Accepted, Host, PairedDevices};
use kriyon_core::session::SessionStatus;
use kriyon_core::standing::StandingState;
use kriyon_remote::authorize::PendingWrite;
use kriyon_remote::codec::Decoded;
use kriyon_remote::control::Change;
use kriyon_remote::fanout::RequesterId;
use kriyon_remote::message::{
    EndpointId, FromDevice, ProjectInfo, RefuseReason, Role, SessionInfo, ToDevice,
};
use parking_lot::Mutex;

pub use super::{loopback, on_loopback, run, wait_until, RecordingEvents};
use kriyon_core::daemon::DaemonEvent;

use crate::host_runtime::{
    DaemonAsk, EntriesBuilt, FolderListing, LiveSession, RemoteStart, Serve, ServeHost,
};
use kriyon_remote::authorize::ProjectFolder;
use kriyon_remote::message::EntriesUnavailable;

/// The app, faked: one session "s", paired devices in a map.
pub struct FakeHost {
    pub paired: Mutex<HashMap<EndpointId, Role>>,
    pub gate: Mutex<kriyon_remote::writer::SessionGate>,
    pub typed: Mutex<Vec<u8>>,
    /// Typing fills Claude Code's input box, as the daemon would see it.
    pub fills_input_box: std::sync::atomic::AtomicBool,
    pub onlooked: Mutex<HashSet<String>>,
    pub title: Mutex<String>,
    /// The host's sessions, in its order, instead of the one session "s".
    pub sessions: Mutex<Option<Vec<SessionInfo>>>,
    /// The push tokens devices gave, in order.
    pub push_tokens: Mutex<Vec<(EndpointId, u32, Vec<u8>)>>,
    /// Each project's folder, as the check sees it; unknown ids have none.
    pub folders: Mutex<HashMap<String, ProjectFolder>>,
    /// The starts asked for, and what each one comes to.
    pub starts: Mutex<Vec<(EndpointId, RemoteStart)>>,
    pub start_result: Mutex<Result<String, RefuseReason>>,
    /// The host's projects, as devices are told them.
    pub projects: Mutex<Vec<ProjectInfo>>,
    /// The host account's [Plan limits].
    pub usage: Mutex<kriyon_remote::message::PlanUsage>,
    /// What the serving layer recorded, in order ([Remote audit log]).
    pub recorded: Mutex<Vec<kriyon_remote::audit::AuditEvent>>,
    /// Session "s"'s readable-view entries as built now, and how often they
    /// were built.
    pub entries: Mutex<Result<Vec<kriyon_core::readable::Keyed>, EntriesUnavailable>>,
    pub builds: std::sync::atomic::AtomicUsize,
    /// How many times the serving layer called the app.
    pub calls: std::sync::atomic::AtomicUsize,
    /// How long a start takes, so a test can drop the link mid-start.
    pub start_delay: Mutex<Duration>,
    /// How long a project's folder takes to look up: the window before a
    /// start, for a test to remove the device in.
    pub folder_delay: Mutex<Duration>,
    /// Sessions earlier starts made, by request id.
    pub started: Mutex<HashMap<[u8; 16], Result<String, RefuseReason>>>,
    /// Told every change of control, as the app's writers tell it.
    pub serve: Mutex<Option<Serve>>,
    /// The shared sign-ins devices asked for (device, user code).
    pub sign_in_asks: Mutex<Vec<(EndpointId, String)>>,
    /// How the person answers them; `None`: nobody answers (dropped).
    pub sign_in_answer: Mutex<Option<kriyon_remote::message::SignInAnswer>>,
    /// The folder paths devices asked to list, and what each listing is.
    pub listed: Mutex<Vec<Option<String>>>,
    pub folder_listing: Mutex<Result<FolderListing, RefuseReason>>,
    /// The projects devices asked to add (path, new folder). Each is added
    /// to `projects` under the path it comes to.
    pub added: Mutex<Vec<(String, Option<String>)>>,
}

impl FakeHost {
    pub fn tell(&self, change: Option<Change>) {
        let serve = self.serve.lock().clone();
        if let (Some(serve), Some(change)) = (serve, change) {
            serve.broadcast_control("s", change);
        }
    }
}

impl Default for FakeHost {
    fn default() -> Self {
        let mut gate = kriyon_remote::writer::SessionGate::new(5, (80, 24));
        gate.set_run(1);
        Self {
            paired: Mutex::default(),
            gate: Mutex::new(gate),
            typed: Mutex::default(),
            fills_input_box: std::sync::atomic::AtomicBool::new(false),
            onlooked: Mutex::default(),
            title: Mutex::default(),
            sessions: Mutex::default(),
            push_tokens: Mutex::default(),
            folders: Mutex::default(),
            starts: Mutex::default(),
            start_result: Mutex::new(Ok("started".into())),
            started: Mutex::default(),
            start_delay: Mutex::new(Duration::ZERO),
            folder_delay: Mutex::new(Duration::ZERO),
            calls: std::sync::atomic::AtomicUsize::new(0),
            recorded: Mutex::default(),
            entries: Mutex::new(Ok(Vec::new())),
            builds: std::sync::atomic::AtomicUsize::new(0),
            usage: Mutex::default(),
            projects: Mutex::new(vec![ProjectInfo {
                id: "p".into(),
                name: "app".into(),
                parked: false,
            }]),
            serve: Mutex::default(),
            sign_in_asks: Mutex::default(),
            sign_in_answer: Mutex::default(),
            listed: Mutex::default(),
            folder_listing: Mutex::new(Err(RefuseReason::FolderNotAllowed)),
            added: Mutex::default(),
        }
    }
}

impl PairedDevices for FakeHost {
    fn role(&self, device: &EndpointId) -> Option<Role> {
        self.paired.lock().get(device).copied()
    }
}

impl FakeHost {
    /// Count one call from the serving layer into the app.
    fn called(&self) {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl ServeHost for FakeHost {
    fn audit(&self, event: kriyon_remote::audit::AuditEvent) {
        self.recorded.lock().push(event);
    }

    fn host_name(&self) -> String {
        self.called();
        "Test Mac".into()
    }
    fn sessions(&self) -> Vec<SessionInfo> {
        self.called();
        if let Some(sessions) = self.sessions.lock().clone() {
            return sessions;
        }
        vec![SessionInfo {
            id: "s".into(),
            title: self.title.lock().clone(),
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
        }]
    }
    fn session(&self, id: &str) -> Option<LiveSession> {
        self.called();
        if id != "s" {
            return None;
        }
        let gate = self.gate.lock();
        Some(LiveSession {
            run: gate.run()?,
            control: gate.control().clone(),
            dialog: gate.dialog(),
            size: gate.screen(),
        })
    }
    fn device_input(
        &self,
        _id: &str,
        device: &EndpointId,
        role: Role,
        write: &PendingWrite,
        bytes: &[u8],
    ) -> Result<bool, RefuseReason> {
        self.called();
        let took = self
            .gate
            .lock()
            .device_write(device, Some(role), write, None)?;
        self.typed.lock().extend_from_slice(bytes);
        if self
            .fills_input_box
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            self.gate.lock().set_input_box(true);
        }
        self.tell(took.change);
        Ok(true)
    }
    fn device_resize(
        &self,
        _id: &str,
        device: &EndpointId,
        role: Role,
        write: &PendingWrite,
        size: (u16, u16),
    ) -> Result<bool, RefuseReason> {
        self.called();
        self.gate
            .lock()
            .device_write(device, Some(role), write, Some(size))?;
        Ok(true)
    }
    fn role_now(&self, device: &EndpointId, connected: Role) -> Option<Role> {
        self.called();
        // Removed from the paired map: not paired; demoted there: at most that.
        let paired = *self.paired.lock().get(device)?;
        Some(if paired == Role::Viewer || connected == Role::Viewer {
            Role::Viewer
        } else {
            Role::Controller
        })
    }

    fn entries(&self, _id: &str, stamp: Option<u64>) -> EntriesBuilt {
        self.called();
        let entries = self.entries.lock().clone();
        match entries {
            Err(reason) => EntriesBuilt::Unavailable(reason),
            Ok(entries) => {
                let now = {
                    use std::hash::{Hash as _, Hasher as _};
                    let mut hasher = std::hash::DefaultHasher::new();
                    for entry in &entries {
                        entry.key.hash(&mut hasher);
                        entry.kind.hash(&mut hasher);
                    }
                    hasher.finish()
                };
                if stamp == Some(now) {
                    return EntriesBuilt::Unchanged;
                }
                self.builds
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                EntriesBuilt::Built {
                    stamp: now,
                    entries,
                }
            }
        }
    }

    fn release(&self, device: &EndpointId) {
        self.called();
        let change = self.gate.lock().release(*device).change;
        self.tell(change);
    }
    fn give_back(&self, id: &str, device: &EndpointId) {
        if id == "s" {
            self.release(device);
        }
    }
    fn project_folder(&self, project_id: &str) -> ProjectFolder {
        self.called();
        let delay = *self.folder_delay.lock();
        std::thread::sleep(delay);
        self.folders
            .lock()
            .get(project_id)
            .copied()
            .unwrap_or(ProjectFolder::NoSuchProject)
    }

    fn projects(&self) -> Vec<ProjectInfo> {
        self.called();
        self.projects.lock().clone()
    }

    fn usage(&self) -> kriyon_remote::message::PlanUsage {
        *self.usage.lock()
    }

    fn started(
        &self,
        _device: &EndpointId,
        request_id: &[u8; 16],
    ) -> Option<Result<String, RefuseReason>> {
        self.called();
        self.started.lock().get(request_id).cloned()
    }

    fn start_session(
        &self,
        device: EndpointId,
        start: RemoteStart,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, RefuseReason>> + Send>>
    {
        self.called();
        // Recorded as soon as it is asked, as the app records a start before
        // its shell opens: a resend finds it.
        let result = self.start_result.lock().clone();
        if let Ok(id) = &result {
            self.started.lock().insert(start.request_id, Ok(id.clone()));
        }
        self.starts.lock().push((device, start));
        let delay = *self.start_delay.lock();
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            result
        })
    }

    fn set_push_token(&self, device: &EndpointId, key_id: u32, sealed: Vec<u8>) {
        self.called();
        self.push_tokens.lock().push((*device, key_id, sealed));
    }
    fn forget_push_token(&self, device: &EndpointId) {
        self.called();
        self.push_tokens.lock().retain(|(kept, ..)| kept != device);
    }
    fn relay_sign_in_ask(
        &self,
        device: &EndpointId,
        user_code: String,
        answer: crate::host_runtime::SignInReply,
    ) {
        self.called();
        self.sign_in_asks.lock().push((*device, user_code));
        if let Some(said) = *self.sign_in_answer.lock() {
            let _ = answer.send(said);
        }
    }
    fn list_folders(&self, path: Option<&str>) -> Result<FolderListing, RefuseReason> {
        self.called();
        self.listed.lock().push(path.map(str::to_string));
        self.folder_listing.lock().clone()
    }

    fn add_project(&self, path: &str, new_folder: Option<&str>) -> Result<String, RefuseReason> {
        self.called();
        self.added
            .lock()
            .push((path.to_string(), new_folder.map(str::to_string)));
        let id = new_folder.map_or_else(|| path.to_string(), |name| format!("{path}/{name}"));
        self.projects.lock().push(ProjectInfo {
            id: id.clone(),
            name: new_folder.unwrap_or(path).to_string(),
            parked: false,
        });
        Ok(id)
    }

    fn set_onlooked(&self, id: &str, onlooked: bool) {
        self.called();
        let mut set = self.onlooked.lock();
        if onlooked {
            set.insert(id.to_string());
        } else {
            set.remove(id);
        }
    }
}

pub struct World {
    pub host: Arc<Host>,
    pub fake: Arc<FakeHost>,
    pub serve: Serve,
    pub asks: Arc<Mutex<Vec<RequesterId>>>,
    /// The [Output history] the session's daemon was asked for, by id.
    pub history_asks: Arc<Mutex<Vec<RequesterId>>>,
    /// Pairing connections, as the host accepts them.
    pub pairing: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<crate::host::PairLink>>,
}

/// A host serving one live session "s", whose daemon is the test.
pub async fn world() -> World {
    world_on(loopback()).await
}

/// [`world`], listening on `bind`: a fixed port lets a restarted host be
/// dialed at the address its devices stored.
pub async fn world_on(bind: SocketAddr) -> World {
    let fake = Arc::new(FakeHost::default());
    *fake.title.lock() = "first".into();
    // A fixed port may still be held for a moment by the endpoint that had
    // it, or briefly by another test's: tried again for up to two seconds.
    let config = LinkConfig {
        bind,
        ..LinkConfig::new([9; 32])
    };
    let mut tries = 0;
    let host = loop {
        match Host::bind(&config, Arc::clone(&fake) as Arc<dyn PairedDevices>, 60).await {
            Ok(host) => break Arc::new(host),
            Err(why) => {
                tries += 1;
                assert!(tries < 40, "host: {why:?}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    world_with(host, fake)
}

/// A world hosted on `endpoint` (one with a relay, say), as the app hosts
/// on the endpoint it also dials out from. Within a runtime: it spawns.
#[must_use]
pub fn world_on_endpoint(endpoint: iroh::Endpoint) -> World {
    let fake = Arc::new(FakeHost::default());
    *fake.title.lock() = "first".into();
    let host = Arc::new(Host::on_endpoint(
        endpoint,
        Arc::clone(&fake) as Arc<dyn PairedDevices>,
        60,
    ));
    world_with(host, fake)
}

/// Serve session "s" from `host` for `fake`, accepting every device.
fn world_with(host: Arc<Host>, fake: Arc<FakeHost>) -> World {
    let serve = Serve::new(Arc::clone(&fake) as Arc<dyn ServeHost>);
    *fake.serve.lock() = Some(serve.clone());
    let asks = Arc::new(Mutex::new(Vec::new()));
    let history_asks = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::clone(&asks);
    let history_asked = Arc::clone(&history_asks);
    serve.attach(
        "s",
        move |ask| match ask {
            DaemonAsk::Snapshot(id) => asked.lock().push(id),
            DaemonAsk::History(id) => history_asked.lock().push(id),
        },
        || (80, 24),
    );
    let _ = serve.on_event("s", DaemonEvent::Hello { run: 1 });
    let accepting = Arc::clone(&host);
    let serving = serve.clone();
    let (paired, pairing) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(accepted) = accepting.accept().await {
            match accepted {
                Accepted::Remote(link) => {
                    tokio::spawn(serving.clone().serve(Arc::new(link)));
                }
                // The test pairs: it takes them from `pairing`.
                Accepted::Pair(link) => {
                    let _ = paired.send(link);
                }
            }
        }
    });
    World {
        host,
        fake,
        serve,
        asks,
        history_asks,
        pairing: tokio::sync::Mutex::new(pairing),
    }
}

/// A paired device of `role`, connected, past `Welcome`.
pub async fn device(
    world: &World,
    key: u8,
    role: Role,
) -> (
    Device,
    DeviceLink,
    MessageWriter<FromDevice>,
    MessageReader<ToDevice>,
) {
    device_speaking(world, key, role, 0).await
}

/// [`device`], its `Hello` saying protocol minor `minor`.
pub async fn device_speaking(
    world: &World,
    key: u8,
    role: Role,
    minor: u16,
) -> (
    Device,
    DeviceLink,
    MessageWriter<FromDevice>,
    MessageReader<ToDevice>,
) {
    let phone = Device::bind(&LinkConfig {
        bind: loopback(),
        ..LinkConfig::new([key; 32])
    })
    .await
    .expect("device");
    world.fake.paired.lock().insert(phone.id(), role);
    let link = phone.connect(world.host.addr()).await.expect("connect");
    let (mut writer, mut reader) = link.open_stream().await.expect("control");
    writer
        .send(&FromDevice::Hello {
            app_version: "test".into(),
            protocol_minor: minor,
        })
        .await
        .expect("hello");
    let welcome = next(&mut reader).await;
    assert!(
        matches!(&welcome, ToDevice::Welcome { role: r, .. } if *r == role),
        "{welcome:?}"
    );
    let projects = next(&mut reader).await;
    assert_eq!(
        projects,
        ToDevice::ProjectList {
            projects: world.fake.projects.lock().clone()
        },
        "the project list follows Welcome"
    );
    let usage = next(&mut reader).await;
    assert_eq!(
        usage,
        ToDevice::Usage {
            usage: *world.fake.usage.lock()
        },
        "then the plan's use"
    );
    (phone, link, writer, reader)
}

pub async fn next(reader: &mut MessageReader<ToDevice>) -> ToDevice {
    match tokio::time::timeout(Duration::from_secs(10), reader.next()).await {
        Ok(Ok(Some(Decoded::Message(message)))) => message,
        other => panic!("no message: {other:?}"),
    }
}

/// The next requester id the daemon (the test) is asked a snapshot for.
pub async fn asked(world: &World) -> RequesterId {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(id) = world.asks.lock().pop() {
            return id;
        }
        assert!(Instant::now() < deadline, "no snapshot asked for");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The daemon (the test) answers snapshot `id` with `screen`.
pub fn answer(world: &World, id: RequesterId, screen: &[u8]) {
    let _ = world
        .serve
        .on_event("s", DaemonEvent::Snapshot { id, bytes: screen });
    let _ = world.serve.on_event("s", DaemonEvent::SnapshotEnd { id });
}

pub async fn open(link: &DeviceLink) -> (MessageWriter<FromDevice>, MessageReader<ToDevice>) {
    open_with(link, true).await
}

/// Open session "s", with its screen or for its entries only.
pub async fn open_with(
    link: &DeviceLink,
    screen: bool,
) -> (MessageWriter<FromDevice>, MessageReader<ToDevice>) {
    let (mut writer, reader) = link.open_stream().await.expect("session stream");
    writer
        .send(&FromDevice::Open {
            session_id: "s".into(),
            screen,
        })
        .await
        .expect("open");
    (writer, reader)
}
