//! The [Host]'s side: the accept loop, pairing, and cutting a device off.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use iroh::endpoint::{Accepting, Connection, IncomingAddr, WeakConnectionHandle};
use iroh::{Endpoint, EndpointAddr};
use kriyon_remote::audit::{AuditEvent, DialRefusal};
use kriyon_remote::codec::Decoded;
use kriyon_remote::link_policy::{CloseCode, CodeCheck, Counted, PendingPairing, RateLimit};
use kriyon_remote::message::{
    EndpointId, FromDevice, PairFromDevice, PairToDevice, RefuseReason, Role, ToDevice,
};
use kriyon_remote::pairing::{
    account_exporter_context, check_device_name, exporter_context, pairing_code, PairingSecret,
    ACCOUNT_EXPORTER_LABEL, EXPORTED_LEN, EXPORTER_LABEL,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::endpoint::{close, gone, LinkConfig, LinkError, ALPN_PAIR, ALPN_REMOTE};
use crate::framed::{MessageReader, MessageWriter};

/// Handshakes under way at once; past that a new one is ignored. Relay
/// connections carry no source address, so the per-address limit can't
/// stand in for this.
pub const MAX_HANDSHAKES: usize = 64;

/// Pairing connections held at once while a pairing is open.
pub const MAX_PAIR_LINKS: usize = 4;

/// Connections one paired device may hold: one more closes its oldest, so a
/// device that reconnects before its old link ends keeps working.
pub const MAX_LINKS_PER_DEVICE: usize = 4;

/// How long the host waits for a device to read a last message (`Paired`,
/// `Refused`) and hang up, before it closes the connection itself.
const FAREWELL: Duration = Duration::from_secs(5);

/// The window the unpaired-handshake limit counts over.
const UNPAIRED_WINDOW: Duration = Duration::from_secs(60);

/// The longest one handshake may take. Each runs on its own, so a slow or
/// stalled one only holds itself up.
const HANDSHAKE_WITHIN: Duration = Duration::from_secs(10);

/// The longest a pairing device may take to send its `PairRequest`. It
/// sends it as soon as it connects; a connection that says nothing holds one
/// of the few places a pairing has ([`MAX_PAIR_LINKS`]), so it isn't held
/// long.
pub const PAIR_REQUEST_WITHIN: Duration = Duration::from_secs(10);

/// Admitted connections waiting for the app to take them.
const ADMITTED_QUEUE: usize = 16;

/// Refused dials recorded per [`UNPAIRED_WINDOW`] ([Remote audit log]): past
/// that the log says so once and the rest go unrecorded, so a stranger who
/// keeps dialing can't push everything else out of the log.
const DIAL_RECORDS_PER_WINDOW: u32 = 20;

/// [Account pairing]s taken up from one device per [`UNPAIRED_WINDOW`]:
/// each asks the relay account and brings Kriyon forward for a code, so a
/// device on the account that keeps asking can't keep doing either. Counted
/// by device, so one that asks too often uses up only its own.
pub const ACCOUNT_ASKS_PER_MINUTE: u32 = 5;

/// [Account pairing]s taken up from all devices together per
/// [`UNPAIRED_WINDOW`]: what the relay account is asked at most, however
/// many keys a stranger asks under.
pub const ACCOUNT_ASKS_IN_ALL_PER_MINUTE: u32 = 30;

/// The two counts an [Account pairing] is held to.
struct AccountAsks {
    by_device: RateLimit<EndpointId>,
    in_all: RateLimit<()>,
}

impl AccountAsks {
    fn new() -> Self {
        Self {
            by_device: RateLimit::new(ACCOUNT_ASKS_PER_MINUTE, UNPAIRED_WINDOW),
            in_all: RateLimit::new(ACCOUNT_ASKS_IN_ALL_PER_MINUTE, UNPAIRED_WINDOW),
        }
    }

    /// Count one ask from `device`; false when it or the host has had its
    /// share. A device over its own limit uses up none of the host's.
    fn take(&mut self, device: &EndpointId, now: Instant) -> bool {
        if self.by_device.over(device, now) || self.in_all.count(&(), now) == Counted::Over {
            return false;
        }
        self.by_device.record(*device, now);
        true
    }
}

/// Where a host's records go: the app's [Remote audit log].
pub type AuditSink = Arc<dyn Fn(AuditEvent) + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic elsewhere while holding the lock leaves the data as it was;
    // carrying on is safer than taking the host down.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Who the host has paired, as the app's store knows it.
pub trait PairedDevices: Send + Sync + 'static {
    /// The role of `device` if it is paired.
    fn role(&self, device: &EndpointId) -> Option<Role>;
}

/// The devices on this host's [Relay account], for [Account pairing]
/// (ADR-0067): whether the account lists `device` right now (a fresh look,
/// never a copy kept from before).
pub trait AccountDevices: Send + Sync + 'static {
    fn lists(
        &self,
        device: EndpointId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>;
}

/// The host's endpoint and its accept loop. The loop runs in the background
/// from [`Host::bind`] until the host is dropped or closed; [`Host::accept`]
/// hands out what it admitted.
pub struct Host {
    shared: Arc<Shared>,
    admitted: tokio::sync::Mutex<mpsc::Receiver<Accepted>>,
    driver: JoinHandle<()>,
}

struct Shared {
    endpoint: Endpoint,
    /// Remote access is on: the host takes connections. Off, it offers no
    /// protocol and admits nothing, and its links have been closed.
    accepting: std::sync::atomic::AtomicBool,
    id: EndpointId,
    paired: Arc<dyn PairedDevices>,
    pairing: Mutex<Option<PendingPairing>>,
    /// The connection of the device that took the pending pairing: once it
    /// is gone, an [Account pairing] need not wait for that pairing to end.
    taker: Mutex<Option<WeakConnectionHandle>>,
    /// The relay account a device may ask to pair through; none: only QR.
    account: Mutex<Option<Arc<dyn AccountDevices>>>,
    unpaired: Mutex<RateLimit<IpAddr>>,
    /// Live remote connections by device. Also the lock that makes the
    /// role check and the registration one step, so [`Host::cut_off`] can't
    /// fall between them.
    live: Mutex<Vec<(EndpointId, WeakConnectionHandle)>>,
    /// Places for handshakes under way, and for pairing connections held.
    handshakes: Arc<tokio::sync::Semaphore>,
    pair_links: Arc<tokio::sync::Semaphore>,
    /// Where refused dials are recorded, once the app said where.
    audit: Mutex<Option<AuditSink>>,
    dial_records: Mutex<RateLimit<()>>,
    /// [Account pairing]s asked lately ([`ACCOUNT_ASKS_PER_MINUTE`]).
    account_asks: Mutex<AccountAsks>,
}

/// A connection the accept loop let through.
pub enum Accepted {
    /// A paired device on `kriyon/remote/1`.
    Remote(RemoteLink),
    /// A device on `kriyon/pair/1` while a pairing is pending.
    Pair(PairLink),
}

impl Host {
    /// Bind the host's endpoint and start accepting. `unpaired_per_minute` is
    /// how many refused handshakes one source may cause a minute before the
    /// host ignores its new handshakes. The limit goes by address, since the
    /// peer's id is only known after a handshake: during an attack from a
    /// shared address (a café's NAT), a paired device behind it waits too.
    ///
    /// # Errors
    /// [`LinkError::Bind`].
    pub async fn bind(
        config: &LinkConfig,
        paired: Arc<dyn PairedDevices>,
        unpaired_per_minute: u32,
    ) -> Result<Self, LinkError> {
        let endpoint = crate::endpoint::bind(config, Vec::new()).await?;
        Ok(Self::on_endpoint(endpoint, paired, unpaired_per_minute))
    }

    /// Host on an endpoint this computer already has, which also dials out
    /// as a device: one endpoint, one id, per computer. The host takes every
    /// incoming connection on it, and starts accepting.
    #[must_use]
    pub fn on_endpoint(
        endpoint: Endpoint,
        paired: Arc<dyn PairedDevices>,
        unpaired_per_minute: u32,
    ) -> Self {
        endpoint.set_alpns(vec![ALPN_REMOTE.to_vec()]);
        let shared = Arc::new(Shared {
            id: crate::endpoint::id_bytes(&endpoint),
            endpoint,
            accepting: std::sync::atomic::AtomicBool::new(true),
            paired,
            pairing: Mutex::new(None),
            taker: Mutex::new(None),
            account: Mutex::new(None),
            unpaired: Mutex::new(RateLimit::new(unpaired_per_minute, UNPAIRED_WINDOW)),
            live: Mutex::new(Vec::new()),
            handshakes: Arc::new(tokio::sync::Semaphore::new(MAX_HANDSHAKES)),
            pair_links: Arc::new(tokio::sync::Semaphore::new(MAX_PAIR_LINKS)),
            audit: Mutex::new(None),
            dial_records: Mutex::new(RateLimit::new(DIAL_RECORDS_PER_WINDOW, UNPAIRED_WINDOW)),
            account_asks: Mutex::new(AccountAsks::new()),
        });
        let (sender, receiver) = mpsc::channel(ADMITTED_QUEUE);
        let driver = tokio::spawn(accept_loop(Arc::clone(&shared), sender));
        Self {
            shared,
            admitted: tokio::sync::Mutex::new(receiver),
            driver,
        }
    }

    /// Remote access off: offer no protocol, admit nothing, end any pairing,
    /// and close every device's connection. The endpoint stays, for dialing.
    pub fn stop_accepting(&self) {
        self.shared
            .accepting
            .store(false, std::sync::atomic::Ordering::SeqCst);
        *lock(&self.shared.pairing) = None;
        self.shared.endpoint.set_alpns(Vec::new());
        let live = std::mem::take(&mut *lock(&self.shared.live));
        for (_, handle) in live {
            if let Some(connection) = handle.upgrade() {
                close(&connection, CloseCode::HostClosing);
            }
        }
    }

    /// Record the dials this host refuses with `audit` from now on.
    pub fn record_to(&self, audit: AuditSink) {
        *lock(&self.shared.audit) = Some(audit);
    }

    /// Remote access on again.
    pub fn start_accepting(&self) {
        self.shared
            .accepting
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.shared.offer();
    }

    /// Let devices on `account` ask to pair through it ([Account pairing],
    /// ADR-0067), or (none) only by QR code. The person still types each
    /// one's code.
    pub fn allow_account_pairing(&self, account: Option<Arc<dyn AccountDevices>>) {
        *lock(&self.shared.account) = account;
        self.shared.offer();
    }

    #[must_use]
    pub fn id(&self) -> EndpointId {
        self.shared.id
    }

    /// Where devices on this machine's networks reach the host.
    #[must_use]
    pub fn addr(&self) -> EndpointAddr {
        self.shared.endpoint.addr()
    }

    /// The sockets the host's endpoint listens on.
    #[must_use]
    pub fn bound_sockets(&self) -> Vec<std::net::SocketAddr> {
        self.shared.endpoint.bound_sockets()
    }

    /// The person pressed "Pair a device": serve `kriyon/pair/1` for this
    /// secret and role until it is used, burned, expired or stopped. A new
    /// pairing replaces one still pending.
    pub fn start_pairing(&self, secret: PairingSecret, role: Role) {
        self.start_pairing_from(secret, role, Instant::now());
    }

    /// [`Self::start_pairing`], its time counted from `started`.
    pub(crate) fn start_pairing_from(&self, secret: PairingSecret, role: Role, started: Instant) {
        if !self
            .shared
            .accepting
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        *lock(&self.shared.pairing) = Some(PendingPairing::new(secret, role, started));
        self.shared.offer();
    }

    /// How long the pending pairing has left, by the host's own clock, or
    /// `None` when there is none. Zero once it expired or was burned.
    #[must_use]
    pub fn pairing_time_left(&self) -> Option<Duration> {
        lock(&self.shared.pairing)
            .as_ref()
            .map(|pairing| pairing.time_left(Instant::now()))
    }

    /// Stop serving `kriyon/pair/1`.
    pub fn stop_pairing(&self) {
        self.shared.stop_pairing();
    }

    /// The next connection that passed the peer check, or `None` once the
    /// endpoint is closed. Unpaired peers, pairing outside a pending pairing
    /// and rate-limited sources were closed or ignored before any stream.
    pub async fn accept(&self) -> Option<Accepted> {
        self.admitted.lock().await.recv().await
    }

    /// Close every live connection of `device` with `NotPaired`. Call after
    /// removing it from the store (or changing its role), so it can't stay
    /// connected with what it had.
    pub fn cut_off(&self, device: &EndpointId) {
        self.close_device(device, CloseCode::NotPaired);
    }

    /// Close every live connection of `device` so it reconnects: after its
    /// role changed, it comes back with the new one.
    pub fn reconnect(&self, device: &EndpointId) {
        self.close_device(device, CloseCode::HostClosing);
    }

    fn close_device(&self, device: &EndpointId, code: CloseCode) {
        let mut live = lock(&self.shared.live);
        live.retain(|(id, handle)| {
            let Some(connection) = handle.upgrade() else {
                return false;
            };
            if id == device {
                close(&connection, code);
                return false;
            }
            true
        });
    }

    /// Close the endpoint.
    pub async fn close(&self) {
        self.shared.endpoint.close().await;
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // The loop holds the endpoint; stop it so the endpoint goes too. On a
        // shared endpoint that lives on, offer no protocol any more.
        self.driver.abort();
        self.shared.endpoint.set_alpns(Vec::new());
    }
}

/// Take incoming connections until the endpoint closes. Each handshake runs
/// in its own task, so one that stalls holds up nothing else.
async fn accept_loop(shared: Arc<Shared>, admitted: mpsc::Sender<Accepted>) {
    while let Some(incoming) = shared.endpoint.accept().await {
        let source = match incoming.remote_addr() {
            IncomingAddr::Ip(addr) => Some(addr.ip()),
            _ => None,
        };
        if source.is_some_and(|ip| lock(&shared.unpaired).over(&ip, Instant::now())) {
            // No answer at all: the cheapest thing for a source that keeps
            // failing.
            incoming.ignore();
            continue;
        }
        // Too many under way: ignored, as a failing source is.
        let Ok(place) = Arc::clone(&shared.handshakes).try_acquire_owned() else {
            incoming.ignore();
            continue;
        };
        let Ok(accepting) = incoming.accept() else {
            continue;
        };
        let shared = Arc::clone(&shared);
        let admitted = admitted.clone();
        tokio::spawn(async move {
            let _place = place;
            handshake(shared, accepting, source, admitted).await;
        });
    }
}

async fn handshake(
    shared: Arc<Shared>,
    accepting: Accepting,
    source: Option<IpAddr>,
    admitted: mpsc::Sender<Accepted>,
) {
    // Waits for the whole handshake: nothing sent as 0-RTT is read before it,
    // and the peer's id is proven.
    let Ok(Ok(connection)) = tokio::time::timeout(HANDSHAKE_WITHIN, accepting).await else {
        shared.note_refused(source);
        return;
    };
    if let Some(accepted) = admit(&shared, connection, source) {
        // The app has stopped taking connections only when the host is going.
        let _ = admitted.send(accepted).await;
    }
}

/// The peer check, before any stream: a paired id on the remote ALPN, or any
/// id on the pair ALPN while a pairing is open.
fn admit(shared: &Arc<Shared>, connection: Connection, source: Option<IpAddr>) -> Option<Accepted> {
    let device = *connection.remote_id().as_bytes();
    let refuse = |code, why| {
        close(&connection, code);
        shared.note_refused(source);
        shared.record_refused_dial(device, why);
        None
    };
    if !shared.accepting.load(std::sync::atomic::Ordering::SeqCst) {
        // Remote access is off; nothing gets in, whatever got this far.
        close(&connection, CloseCode::HostClosing);
        return None;
    }
    match connection.alpn() {
        ALPN_REMOTE => {
            // The role check and the registration happen under one lock, so a
            // cut_off after the device is removed can't miss this connection.
            let mut live = lock(&shared.live);
            let Some(role) = shared.paired.role(&device) else {
                drop(live);
                return refuse(CloseCode::NotPaired, DialRefusal::NotPaired);
            };
            live.retain(|(_, handle)| handle.upgrade().is_some());
            // At most a few for one device: its oldest go, so a device that
            // reconnects keeps working and one key can't hold many.
            let mine = live.iter().filter(|(id, _)| *id == device).count();
            let mut over = (mine + 1).saturating_sub(MAX_LINKS_PER_DEVICE);
            live.retain(|(id, handle)| {
                if over == 0 || *id != device {
                    return true;
                }
                over -= 1;
                if let Some(old) = handle.upgrade() {
                    close(&old, CloseCode::HostClosing);
                }
                false
            });
            live.push((device, connection.weak_handle()));
            drop(live);
            Some(Accepted::Remote(RemoteLink {
                connection,
                device,
                role,
            }))
        }
        ALPN_PAIR => {
            let open = lock(&shared.pairing)
                .as_ref()
                .is_some_and(|pairing| pairing.open(Instant::now()));
            // An account pairing is asked for on its connection's request.
            if !open && lock(&shared.account).is_none() {
                return refuse(CloseCode::NoPairing, DialRefusal::NoPairingOpen);
            }
            // A crowd of pairing connections can't hold the host: past the
            // cap, refused as if no pairing were open.
            let Ok(place) = Arc::clone(&shared.pair_links).try_acquire_owned() else {
                close(&connection, CloseCode::NoPairing);
                return None;
            };
            Some(Accepted::Pair(PairLink {
                connection,
                device,
                source,
                shared: Arc::clone(shared),
                place,
            }))
        }
        _ => refuse(CloseCode::ProtocolError, DialRefusal::UnknownProtocol),
    }
}

impl Shared {
    /// Whether the device that took the pending pairing has hung up (its
    /// app closed, say): no code of its is left to type.
    fn taker_gone(&self) -> bool {
        lock(&self.taker).as_ref().is_some_and(|taker| {
            taker
                .upgrade()
                .is_none_or(|connection| connection.close_reason().is_some())
        })
    }

    fn stop_pairing(&self) {
        *lock(&self.pairing) = None;
        self.offer();
    }

    /// Offer what the host takes now: nothing while off; the remote
    /// protocol; and pairing while a QR pairing is pending or devices on the
    /// relay account may ask.
    fn offer(&self) {
        if !self.accepting.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let pairing = lock(&self.pairing).is_some() || lock(&self.account).is_some();
        let mut alpns = vec![ALPN_REMOTE.to_vec()];
        if pairing {
            alpns.push(ALPN_PAIR.to_vec());
        }
        self.endpoint.set_alpns(alpns);
    }

    /// A handshake or proof from `source` was refused: count it toward the
    /// limit.
    fn note_refused(&self, source: Option<IpAddr>) {
        if let Some(ip) = source {
            lock(&self.unpaired).record(ip, Instant::now());
        }
    }

    /// Record that `device`'s dial was refused, up to the limit.
    fn record_refused_dial(&self, device: EndpointId, why: DialRefusal) {
        let Some(audit) = lock(&self.audit).clone() else {
            return;
        };
        let counted = lock(&self.dial_records).count(&(), Instant::now());
        if counted == Counted::Over {
            return;
        }
        audit(AuditEvent::DialRefused { device, why });
        if counted == Counted::Last {
            audit(AuditEvent::DialsRefusedTooOften);
        }
    }
}

/// Tell the device one last thing, then let it hang up (or close after
/// [`FAREWELL`]), so the message isn't lost to a close.
async fn farewell<M: kriyon_remote::codec::Wire>(
    connection: &Connection,
    writer: &mut MessageWriter<M>,
    last: &M,
    code: CloseCode,
) -> Result<(), LinkError> {
    let sent = writer.send(last).await;
    writer.finish();
    // The device hangs up once it has read it; closing first could drop it.
    let _ = tokio::time::timeout(FAREWELL, connection.closed()).await;
    close(connection, code);
    sent
}

/// A paired device's connection.
pub struct RemoteLink {
    connection: Connection,
    device: EndpointId,
    role: Role,
}

impl RemoteLink {
    /// The path the link uses now: straight to the device, or through a
    /// relay; `None` while none is chosen.
    #[must_use]
    pub fn path(&self) -> Option<kriyon_remote::device_view::LinkPath> {
        use kriyon_remote::device_view::LinkPath;
        let paths = self.connection.paths();
        let selected = paths.iter().find(iroh::endpoint::Path::is_selected)?;
        Some(if selected.is_relay() {
            LinkPath::Relay
        } else {
            LinkPath::Direct
        })
    }

    #[must_use]
    pub fn device(&self) -> EndpointId {
        self.device
    }

    /// The role it was paired with, when it connected.
    #[must_use]
    pub fn role(&self) -> Role {
        self.role
    }

    /// The next stream the device opens: the control stream first, then one
    /// per session (at most 16 at once).
    ///
    /// # Errors
    /// A [`LinkError`] once the connection is gone.
    pub async fn accept_stream(
        &self,
    ) -> Result<(MessageWriter<ToDevice>, MessageReader<FromDevice>), LinkError> {
        let (send, recv) = self.connection.accept_bi().await.map_err(|e| gone(&e))?;
        Ok((MessageWriter::new(send), MessageReader::new(recv)))
    }

    /// Close the connection with `code`.
    pub fn close(&self, code: CloseCode) {
        close(&self.connection, code);
    }

    /// Wait until the connection closes, for whatever reason.
    pub async fn closed(&self) {
        self.connection.closed().await;
    }
}

/// A device's pairing connection, before its request is read.
pub struct PairLink {
    connection: Connection,
    device: EndpointId,
    source: Option<IpAddr>,
    shared: Arc<Shared>,
    /// Its place among the pairing connections held: free once it goes.
    place: tokio::sync::OwnedSemaphorePermit,
}

impl PairLink {
    /// Read the device's `PairRequest` (within 30 s), check its name and
    /// proof, and derive the pairing code from this connection. A refusal is
    /// sent to the device and the connection closed.
    ///
    /// # Errors
    /// [`LinkError::Refused`] for a bad name or proof, or another
    /// [`LinkError`] for a broken or silent connection.
    pub async fn request(self) -> Result<PairAttempt, LinkError> {
        let read = tokio::time::timeout(PAIR_REQUEST_WITHIN, async {
            let (send, recv) = self.connection.accept_bi().await.map_err(|e| gone(&e))?;
            let mut reader = MessageReader::<PairFromDevice>::new(recv);
            let request = reader.next().await?;
            Ok::<_, LinkError>((MessageWriter::<PairToDevice>::new(send), request))
        })
        .await;
        let Ok(read) = read else {
            // Counted against its source like a wrong proof: a crowd of
            // silent connections would keep a real device from pairing.
            self.shared.note_refused(self.source);
            self.shared
                .record_refused_dial(self.device, DialRefusal::BadPairRequest);
            close(&self.connection, CloseCode::ProtocolError);
            return Err(LinkError::Connect("no pairing request in time".into()));
        };
        let (mut writer, request) = read?;
        let by_account = matches!(
            request,
            Some(Decoded::Message(PairFromDevice::AccountPairRequest { .. }))
        );
        let bad = |reason| (reason, DialRefusal::BadPairRequest);
        let checked = match request {
            Some(Decoded::Message(PairFromDevice::PairRequest { device_name, proof })) => self
                .check(&device_name, &proof)
                .map(|taken| (device_name, taken))
                .map_err(bad),
            Some(Decoded::Message(PairFromDevice::AccountPairRequest { device_name })) => self
                .check_account(&device_name)
                .await
                .map(|taken| (device_name, taken))
                .map_err(|why| (RefuseReason::NotPaired, why)),
            Some(Decoded::Unknown { .. }) => Err(bad(RefuseReason::UnknownMessage)),
            None => Err(bad(RefuseReason::NotPaired)),
        };
        let (name, (secret, role, time_left)) = match checked {
            Ok(checked) => checked,
            Err((reason, why)) => {
                self.shared.record_refused_dial(self.device, why);
                // Refused whether or not the device is still there to hear it.
                let refused = PairToDevice::Refused { reason };
                let _ = farewell(
                    &self.connection,
                    &mut writer,
                    &refused,
                    CloseCode::NotPaired,
                )
                .await;
                return Err(LinkError::Refused(reason));
            }
        };
        writer
            .send(&PairToDevice::ProofAccepted {
                role,
                expires_in_ms: u64::try_from(time_left.as_millis()).unwrap_or(u64::MAX),
            })
            .await?;
        let mut exported = [0_u8; EXPORTED_LEN];
        let (label, context) = if by_account {
            (
                ACCOUNT_EXPORTER_LABEL,
                account_exporter_context(&self.shared.id, &self.device),
            )
        } else {
            (
                EXPORTER_LABEL,
                exporter_context(&self.shared.id, &self.device, &secret),
            )
        };
        self.connection
            .export_keying_material(&mut exported, label, &context)
            .map_err(|e| LinkError::Connect(format!("{e:?}")))?;
        *lock(&self.shared.taker) = Some(self.connection.weak_handle());
        Ok(PairAttempt {
            role,
            by_account,
            connection: self.connection,
            device: self.device,
            name,
            secret,
            code: pairing_code(&exported),
            writer,
            shared: self.shared,
            place: self.place,
        })
    }

    /// [Account pairing] (ADR-0067): a device with no QR code asks. Only
    /// while the host lets its relay account ask, at most
    /// [`ACCOUNT_ASKS_PER_MINUTE`] from one device, and only from a device the account lists
    /// now; then a pairing made for this device alone takes the place of a
    /// pending one, as a new QR code would, unless another device holds it
    /// (`PendingPairing::gives_way_to`) and is still connected. Returns its secret (the host's own,
    /// never sent), role and time left. Refusals count toward the source's
    /// limit; the device hears `NotPaired` for each, the log why.
    async fn check_account(
        &self,
        name: &str,
    ) -> Result<(PairingSecret, Role, Duration), DialRefusal> {
        let refused = |why| {
            self.shared.note_refused(self.source);
            Err(why)
        };
        let account = lock(&self.shared.account).clone();
        let (Ok(()), Some(account)) = (check_device_name(name), account) else {
            return refused(DialRefusal::NotOnAccount);
        };
        // Counted before the account is asked: each ask is a call to it.
        if !lock(&self.shared.account_asks).take(&self.device, Instant::now()) {
            return refused(DialRefusal::AskedTooOften);
        }
        if !account.lists(self.device).await {
            return refused(DialRefusal::NotOnAccount);
        }
        // The person's own device on their own account: a Controller, as
        // they can change in Settings after.
        let role = Role::Controller;
        let secret = crate::endpoint::generate_secret_key();
        let now = Instant::now();
        let pending = PendingPairing::taken(secret, role, self.device, now);
        let left = pending.time_left(now);
        {
            let mut pairing = lock(&self.shared.pairing);
            if pairing
                .as_ref()
                .is_some_and(|held| !held.gives_way_to(&self.device, now))
                && !self.shared.taker_gone()
            {
                drop(pairing);
                return refused(DialRefusal::PairingBusy);
            }
            *pairing = Some(pending);
        }
        self.shared.offer();
        Ok((secret, role, left))
    }

    /// Check the name and proof; the first right proof takes the pairing.
    /// Returns the secret it took. Every refusal counts toward the source's
    /// limit, without using up the pairing.
    /// The pairing's secret, the role it offers and how long it has left.
    fn check(
        &self,
        name: &str,
        proof: &[u8],
    ) -> Result<(PairingSecret, Role, Duration), RefuseReason> {
        let taken = check_device_name(name).and_then(|()| {
            let mut pairing = lock(&self.shared.pairing);
            let pending = pairing.as_mut().ok_or(RefuseReason::NotPaired)?;
            let now = Instant::now();
            pending.take(&self.device, &self.shared.id, proof, now)?;
            Ok((*pending.secret(), pending.role(), pending.time_left(now)))
        });
        if taken.is_err() {
            self.shared.note_refused(self.source);
        }
        taken
    }
}

/// A device that took the pairing, waiting for the person to type the code
/// it shows.
pub struct PairAttempt {
    /// Its place among the pairing connections held: kept, not read, for
    /// as long as the attempt lives.
    #[allow(dead_code, reason = "held for its drop, which frees the place")]
    place: tokio::sync::OwnedSemaphorePermit,
    connection: Connection,
    device: EndpointId,
    name: String,
    /// The role it is offered.
    role: Role,
    /// Asked for through the relay account, not by QR code.
    by_account: bool,
    /// The pairing this attempt took, to tell it from a newer one.
    secret: PairingSecret,
    code: String,
    writer: MessageWriter<PairToDevice>,
    shared: Arc<Shared>,
}

impl PairAttempt {
    #[must_use]
    pub fn device(&self) -> EndpointId {
        self.device
    }

    /// The name the device gave itself ("named by the device").
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The role it is offered.
    #[must_use]
    pub fn role(&self) -> Role {
        self.role
    }

    /// Whether it asked through the relay account ([Account pairing]), not
    /// by QR code.
    #[must_use]
    pub fn by_account(&self) -> bool {
        self.by_account
    }

    /// Whether this attempt's pairing is over: out of time or burned, or
    /// stopped or replaced by a newer one.
    #[must_use]
    pub fn is_over(&self) -> bool {
        match lock(&self.shared.pairing).as_ref() {
            Some(pending) if pending.secret() == &self.secret => {
                pending.time_left(Instant::now()).is_zero()
            }
            _ => true,
        }
    }

    /// The pairing ran out with no code typed: tell the device `Refused` and
    /// close its connection, as a burned pairing does.
    ///
    /// # Errors
    /// A [`LinkError`] if the device can't be told.
    pub async fn expire(mut self) -> Result<(), LinkError> {
        let refused = PairToDevice::Refused {
            reason: RefuseReason::NotPaired,
        };
        farewell(
            &self.connection,
            &mut self.writer,
            &refused,
            CloseCode::NotPaired,
        )
        .await
    }

    /// The person typed `entered`. On the right code, `store` saves the
    /// device and its role, and only then is the device told `Paired`, so it
    /// can dial in at once. If `store` says it couldn't save, the device is
    /// told `Refused` instead, and the check is `Burned`: a device told it is
    /// paired but not stored would be refused, and stop trying, for good. When the pairing is burned, or this attempt's
    /// pairing has been replaced by a newer one, the device is told `Refused`
    /// and the connection closes; a newer pairing is left as it is.
    ///
    /// # Errors
    /// A [`LinkError`] if the device can't be told.
    pub async fn confirm(
        &mut self,
        entered: &str,
        host_name: &str,
        store: impl FnOnce(EndpointId, Role) -> bool,
    ) -> Result<CodeCheck, LinkError> {
        let check = {
            let mut pairing = lock(&self.shared.pairing);
            match pairing.as_mut() {
                Some(pending)
                    if pending.secret() == &self.secret
                        && pending.taken_by() == Some(self.device) =>
                {
                    let check = pending.check_code(entered, &self.code, Instant::now());
                    if !matches!(check, CodeCheck::Wrong { .. }) {
                        drop(pairing);
                        self.shared.stop_pairing();
                    }
                    check
                }
                // Over, or replaced: this attempt pairs nothing, and a newer
                // pairing is not this attempt's to end.
                _ => CodeCheck::Burned,
            }
        };
        let check = match check {
            CodeCheck::Paired { device, role } if !store(device, role) => CodeCheck::Burned,
            other => other,
        };
        match check {
            CodeCheck::Wrong { .. } => {}
            CodeCheck::Paired { .. } => {
                let paired = PairToDevice::Paired {
                    host_name: host_name.to_string(),
                };
                farewell(
                    &self.connection,
                    &mut self.writer,
                    &paired,
                    CloseCode::HostClosing,
                )
                .await?;
            }
            CodeCheck::Burned => {
                let refused = PairToDevice::Refused {
                    reason: RefuseReason::NotPaired,
                };
                farewell(
                    &self.connection,
                    &mut self.writer,
                    &refused,
                    CloseCode::NotPaired,
                )
                .await?;
            }
        }
        Ok(check)
    }
}
