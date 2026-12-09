//! [Remote access] on the host: the switch, the host endpoint and its accept
//! loop, and the one pairing in progress. Off means no endpoint at all.
//!
//! Kept free of Tauri types so it is tested end to end with a real device
//! over loopback; `remote_cmd` wires it to the app's store and windows.

use std::sync::Arc;

use crate::host::{Accepted, AccountDevices, AuditSink, Host, PairAttempt, RemoteLink};
use kriyon_remote::audit::AuditEvent;
use kriyon_remote::link_policy::{CodeCheck, Counted, RateLimit};
use kriyon_remote::message::{EndpointId, Role};
use kriyon_remote::pairing::PairingInvite;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

mod serve;
pub use serve::*;

/// What the host needs to come up.
pub struct HostSetup {
    /// The host on this computer's one endpoint ([`crate::remote_endpoint`]).
    pub host: Arc<Host>,
    /// Called with the device's name when a device has taken the pairing and
    /// the person should type the code it shows.
    pub on_code_wanted: Arc<dyn Fn(String) + Send + Sync>,
    /// Called with a paired device's id when the last of its connections
    /// closes: it gives back typing control (spec section 5). Not while it
    /// is still here on a newer one.
    pub on_device_gone: Arc<dyn Fn(EndpointId) + Send + Sync>,
    /// Where the host's records go ([Remote audit log]): the switch,
    /// pairings, links and refused dials.
    pub audit: AuditSink,
}

/// The pairing state the UI shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingStatus {
    /// No pairing pending.
    Idle,
    /// The QR code is up until `expires_at_ms`; no device has taken it yet.
    Waiting { role: Role, expires_at_ms: i64 },
    /// A device took it; the person should type its code before
    /// `expires_at_ms`.
    CodeWanted {
        role: Role,
        device_name: String,
        expires_at_ms: i64,
        /// Asked for through the relay account ([Account pairing]): there
        /// is no QR code on screen, so the app asks the person itself.
        by_account: bool,
    },
    /// Five minutes passed: start again with a new QR code.
    Expired,
    /// Three wrong codes: start again with a new QR code.
    Burned,
}

/// Now, in ms since the epoch.
#[must_use]
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The host side of [Remote access], one per app.
#[derive(Default)]
pub struct RemoteRuntime {
    running: Mutex<Option<Running>>,
    /// What serves paired devices' streams, set once at app start.
    serve: std::sync::Mutex<Option<Serve>>,
    /// The relay account devices may ask to pair through, kept across
    /// turning Remote access off and on.
    account: Mutex<Option<Arc<dyn AccountDevices>>>,
}

struct Running {
    host: Arc<Host>,
    accept: JoinHandle<()>,
    pairing: Arc<Mutex<Pairing>>,
    /// Paired devices' connections, while they last.
    links: Arc<Mutex<Vec<Arc<RemoteLink>>>>,
    audit: AuditSink,
}

#[derive(Default)]
struct Pairing {
    role: Option<Role>,
    attempt: Option<PairAttempt>,
    /// Three wrong codes ended it; shown until the person starts again.
    burned: bool,
}

/// What typing a code did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeOutcome {
    /// Paired and stored.
    Paired {
        device: EndpointId,
        name: String,
        role: Role,
    },
    /// Wrong; this many tries left.
    Wrong { tries_left: u32 },
    /// Burned: start again with a new QR code.
    Burned,
    /// No device is waiting for a code.
    NoAttempt,
}

impl RemoteRuntime {
    /// Serve paired devices with `serve` from the next `turn_on` on. Without
    /// it, their connections are held but not served.
    pub fn serve_with(&self, serve: Serve) {
        if let Ok(mut slot) = self.serve.lock() {
            *slot = Some(serve);
        }
    }

    /// Bring the host endpoint up. Does nothing if it is already up.
    ///
    /// # Errors
    /// Why the endpoint couldn't be bound.
    pub async fn turn_on(&self, setup: HostSetup) -> Result<(), String> {
        let mut running = self.running.lock().await;
        if running.is_some() {
            return Ok(());
        }
        let host = setup.host;
        let audit = setup.audit;
        host.record_to(Arc::clone(&audit));
        host.start_accepting();
        host.allow_account_pairing(self.account.lock().await.clone());
        let pairing = Arc::new(Mutex::new(Pairing::default()));
        let links = Arc::new(Mutex::new(Vec::new()));
        let serve = self.serve.lock().ok().and_then(|slot| slot.clone());
        let accept = tokio::spawn(accept_loop(
            Arc::clone(&host),
            Arc::clone(&pairing),
            Arc::clone(&links),
            serve,
            setup.on_code_wanted,
            setup.on_device_gone,
            Arc::clone(&audit),
        ));
        audit(AuditEvent::RemoteAccess { on: true });
        *running = Some(Running {
            host,
            accept,
            pairing,
            links,
            audit,
        });
        Ok(())
    }

    /// Stop accepting: every device's connection and any pairing go. The
    /// endpoint itself is its owner's to close.
    pub async fn turn_off(&self) {
        let Some(running) = self.running.lock().await.take() else {
            return;
        };
        running.accept.abort();
        running.links.lock().await.clear();
        running.pairing.lock().await.attempt = None;
        running.host.stop_accepting();
        (running.audit)(AuditEvent::RemoteAccess { on: false });
    }

    /// Let devices on `account` ask to pair through our relay ([Account
    /// pairing], ADR-0067), or (none) only by QR code: the app passes its
    /// relay account while signed in with the relay on.
    pub async fn allow_account_pairing(&self, account: Option<Arc<dyn AccountDevices>>) {
        *self.account.lock().await = account.clone();
        if let Some(running) = self.running.lock().await.as_ref() {
            running.host.allow_account_pairing(account);
        }
    }

    pub async fn is_on(&self) -> bool {
        self.running.lock().await.is_some()
    }

    /// Start a pairing for `role` and return what the QR code shows.
    ///
    /// # Errors
    /// When remote access is off.
    pub async fn start_pairing(&self, role: Role) -> Result<PairingInvite, String> {
        self.start_pairing_from(role, std::time::Instant::now())
            .await
    }

    /// [`Self::start_pairing`], its five minutes counted from `started`.
    async fn start_pairing_from(
        &self,
        role: Role,
        started: std::time::Instant,
    ) -> Result<PairingInvite, String> {
        let running = self.running.lock().await;
        let running = running.as_ref().ok_or("remote access is off")?;
        // A fresh secret each time, kept in memory only.
        let secret = crate::endpoint::generate_secret_key();
        running.host.start_pairing_from(secret, role, started);
        *running.pairing.lock().await = Pairing {
            role: Some(role),
            attempt: None,
            burned: false,
        };
        (running.audit)(AuditEvent::PairingStarted { role });
        // A device on the same tailnet reaches this computer from anywhere.
        let tailscale = crate::invite::tailscale_ips().await;
        Ok(crate::invite::invite_on(&running.host, secret, &tailscale))
    }

    /// Stop the pairing in progress, if any.
    pub async fn stop_pairing(&self) {
        if let Some(running) = self.running.lock().await.as_ref() {
            let was_up = running.host.pairing_time_left().is_some();
            running.host.stop_pairing();
            *running.pairing.lock().await = Pairing::default();
            if was_up {
                (running.audit)(AuditEvent::PairingStopped);
            }
        }
    }

    pub async fn pairing_status(&self) -> PairingStatus {
        self.pairing_status_after(std::time::Duration::ZERO).await
    }

    /// The pairing state as it will stand `elapsed` from now. The deadline is
    /// the host's own (its pending pairing's), so the two never disagree.
    pub async fn pairing_status_after(&self, elapsed: std::time::Duration) -> PairingStatus {
        let running = self.running.lock().await;
        let Some(running) = running.as_ref() else {
            return PairingStatus::Idle;
        };
        let pairing = running.pairing.lock().await;
        if pairing.burned {
            return PairingStatus::Burned;
        }
        let (Some(role), Some(left)) = (pairing.role, running.host.pairing_time_left()) else {
            return PairingStatus::Idle;
        };
        let left = left.saturating_sub(elapsed);
        if left.is_zero() {
            return PairingStatus::Expired;
        }
        let expires_at_ms = now_ms() + i64::try_from(left.as_millis()).unwrap_or(i64::MAX);
        match &pairing.attempt {
            None => PairingStatus::Waiting {
                role,
                expires_at_ms,
            },
            Some(attempt) => PairingStatus::CodeWanted {
                role,
                device_name: attempt.name().to_string(),
                expires_at_ms,
                by_account: attempt.by_account(),
            },
        }
    }

    /// The person typed `code` for the device that took the pairing. On the
    /// right code `store` keeps the device (id, name, role) before the device
    /// is told it is paired; if it can't, the pairing ends as burned.
    ///
    /// # Errors
    /// When the device can't be told.
    pub async fn enter_code(
        &self,
        code: &str,
        host_name: &str,
        store: impl FnOnce(EndpointId, &str, Role) -> bool,
    ) -> Result<CodeOutcome, String> {
        let (pairing, audit) = {
            let running = self.running.lock().await;
            match running.as_ref() {
                Some(running) => (Arc::clone(&running.pairing), Arc::clone(&running.audit)),
                None => return Ok(CodeOutcome::NoAttempt),
            }
        };
        let mut pairing = pairing.lock().await;
        let Some(attempt) = pairing.attempt.as_mut() else {
            return Ok(CodeOutcome::NoAttempt);
        };
        let name = attempt.name().to_string();
        let asking = attempt.device();
        // Recorded as checked, before the device is told: a device that
        // can't be told is still one the person paired, or burned.
        let check = attempt
            .confirm(code, host_name, |device, role| {
                let kept = store(device, &name, role);
                if kept {
                    audit(AuditEvent::Paired {
                        device,
                        name: name.clone(),
                        role,
                    });
                }
                kept
            })
            .await;
        match &check {
            Ok(CodeCheck::Wrong { tries_left }) => audit(AuditEvent::PairingWrongCode {
                device: asking,
                tries_left: *tries_left,
            }),
            Ok(CodeCheck::Burned) => audit(AuditEvent::PairingBurned { device: asking }),
            Ok(CodeCheck::Paired { .. }) | Err(_) => {}
        }
        Ok(match check.map_err(|e| e.to_string())? {
            CodeCheck::Wrong { tries_left } => CodeOutcome::Wrong { tries_left },
            CodeCheck::Paired { device, role } => {
                *pairing = Pairing::default();
                CodeOutcome::Paired { device, name, role }
            }
            CodeCheck::Burned => {
                *pairing = Pairing {
                    burned: true,
                    ..Pairing::default()
                };
                CodeOutcome::Burned
            }
        })
    }

    /// Close every connection of `device` (removed, or made a Viewer).
    pub async fn cut_off(&self, device: &EndpointId) {
        if let Some(running) = self.running.lock().await.as_ref() {
            running.host.cut_off(device);
            running
                .links
                .lock()
                .await
                .retain(|link| link.device() != *device);
        }
    }

    /// Close every connection of `device` so it comes back with its new role.
    pub async fn reconnect(&self, device: &EndpointId) {
        if let Some(running) = self.running.lock().await.as_ref() {
            running.host.reconnect(device);
            running
                .links
                .lock()
                .await
                .retain(|link| link.device() != *device);
        }
    }

    /// The host's endpoint id, while on.
    pub async fn host_id(&self) -> Option<EndpointId> {
        self.running.lock().await.as_ref().map(|r| r.host.id())
    }
}

/// Take what the host admits: pairing devices get their request read and,
/// once one took the pairing, the person is asked for its code; paired
/// devices' connections are served by `serve`.
/// A device's links recorded per [`LINK_RECORDS_WINDOW`] ([Remote audit
/// log]): past that the log says so once and its links go unrecorded for a
/// while, so a paired device that reconnects nonstop can't push everything
/// else out of the log. Far more than a phone on a poor network makes.
const LINK_RECORDS_PER_MINUTE: u32 = 30;
const LINK_RECORDS_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

async fn accept_loop(
    host: Arc<Host>,
    pairing: Arc<Mutex<Pairing>>,
    links: Arc<Mutex<Vec<Arc<RemoteLink>>>>,
    serve: Option<Serve>,
    on_code_wanted: Arc<dyn Fn(String) + Send + Sync>,
    on_device_gone: Arc<dyn Fn(EndpointId) + Send + Sync>,
    audit: AuditSink,
) {
    let mut link_records = RateLimit::new(LINK_RECORDS_PER_MINUTE, LINK_RECORDS_WINDOW);
    while let Some(accepted) = host.accept().await {
        match accepted {
            Accepted::Remote(link) => {
                let link = Arc::new(link);
                let counted = link_records.count(&link.device(), std::time::Instant::now());
                let recorded = counted != Counted::Over;
                if recorded {
                    audit(AuditEvent::DeviceConnected {
                        device: link.device(),
                        role: link.role(),
                    });
                }
                if counted == Counted::Last {
                    audit(AuditEvent::LinkedTooOften {
                        device: link.device(),
                    });
                }
                links.lock().await.push(Arc::clone(&link));
                if let Some(serve) = &serve {
                    // Where this host is now, as of this link (ADR-0065).
                    let tailscale = crate::invite::tailscale_ips().await;
                    let (addrs, relay_url) = crate::invite::reachable(&host, &tailscale);
                    serve.set_reachable(addrs, relay_url);
                    tokio::spawn(serve.clone().serve(Arc::clone(&link)));
                }
                let links = Arc::clone(&links);
                let on_device_gone = Arc::clone(&on_device_gone);
                let audit = Arc::clone(&audit);
                tokio::spawn(async move {
                    link.closed().await;
                    let device = link.device();
                    let still_linked = {
                        let mut links = links.lock().await;
                        links.retain(|held| !Arc::ptr_eq(held, &link));
                        links.iter().any(|held| held.device() == device)
                    };
                    if recorded {
                        audit(AuditEvent::DeviceDisconnected { device });
                    }
                    // Back on a newer link (another network) before this one
                    // was seen dead: it is still here, and keeps what it holds.
                    if !still_linked {
                        on_device_gone(device);
                    }
                });
            }
            Accepted::Pair(link) => {
                let host = Arc::clone(&host);
                let pairing = Arc::clone(&pairing);
                let on_code_wanted = Arc::clone(&on_code_wanted);
                let audit = Arc::clone(&audit);
                tokio::spawn(async move {
                    // A wrong proof was already refused, counted and recorded.
                    let Ok(attempt) = link.request().await else {
                        return;
                    };
                    let name = attempt.name().to_string();
                    let device = attempt.device();
                    audit(AuditEvent::PairingAsked {
                        device,
                        name: name.clone(),
                        by_account: attempt.by_account(),
                    });
                    {
                        let mut pairing = pairing.lock().await;
                        // An account pairing has no QR code before it, so
                        // its role comes with the attempt.
                        pairing.role = Some(attempt.role());
                        pairing.burned = false;
                        pairing.attempt = Some(attempt);
                    }
                    on_code_wanted(name);
                    expire_unanswered(&host, &pairing, device).await;
                });
            }
        }
    }
}

/// Wait out the pairing `device` took. If its code was never typed, tell
/// the device and close its connection: nothing else would, and it would
/// wait on, holding one of the few pairing links. An attempt that was
/// answered, stopped or replaced meanwhile is no longer held, or not over.
async fn expire_unanswered(host: &Host, pairing: &Mutex<Pairing>, device: EndpointId) {
    tokio::time::sleep(host.pairing_time_left().unwrap_or_default()).await;
    let unanswered = {
        let mut pairing = pairing.lock().await;
        match &pairing.attempt {
            Some(attempt) if attempt.device() == device && attempt.is_over() => {
                pairing.attempt.take()
            }
            _ => None,
        }
    };
    if let Some(attempt) = unanswered {
        // A device that can't be told has gone already.
        let _ = attempt.expire().await;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;

    use crate::device::Device;
    use crate::host::PairedDevices;
    use crate::invite::host_addr;
    use crate::LinkConfig;
    use kriyon_remote::audit::DialRefusal;
    use kriyon_remote::message::RefuseReason;
    use std::net::SocketAddr;

    use super::*;

    #[derive(Default)]
    struct Store(StdMutex<HashMap<EndpointId, (String, Role)>>);

    impl PairedDevices for Store {
        fn role(&self, device: &EndpointId) -> Option<Role> {
            self.0
                .lock()
                .expect("lock")
                .get(device)
                .map(|(_, role)| *role)
        }
    }

    fn loopback() -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 0))
    }

    /// What a host recorded, in order ([Remote audit log]).
    type Records = Arc<StdMutex<Vec<AuditEvent>>>;

    async fn setup(store: &Arc<Store>, names: &Arc<StdMutex<Vec<String>>>) -> HostSetup {
        setup_recording(store, names, &Records::default()).await
    }

    async fn setup_recording(
        store: &Arc<Store>,
        names: &Arc<StdMutex<Vec<String>>>,
        records: &Records,
    ) -> HostSetup {
        let names = Arc::clone(names);
        let records = Arc::clone(records);
        let host = Host::bind(
            &LinkConfig {
                bind: loopback(),
                ..LinkConfig::new([1; 32])
            },
            Arc::clone(store) as Arc<dyn PairedDevices>,
            10,
        )
        .await
        .expect("binds");
        HostSetup {
            host: Arc::new(host),
            on_code_wanted: Arc::new(move |name| names.lock().expect("lock").push(name)),
            on_device_gone: Arc::new(|_| {}),
            audit: Arc::new(move |event| records.lock().expect("lock").push(event)),
        }
    }

    fn recorded(records: &Records) -> Vec<AuditEvent> {
        records.lock().expect("lock").clone()
    }

    /// Wait until the host recorded `event`.
    async fn until_recorded(records: &Records, event: &AuditEvent) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !recorded(records).contains(event) {
            assert!(
                std::time::Instant::now() < deadline,
                "never recorded {event:?}: {:?}",
                recorded(records)
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    fn run<F: std::future::Future>(f: F) -> F::Output {
        crate::test_support::run(f)
    }

    #[test]
    fn remote_access_is_off_until_turned_on_and_off_again_after() {
        run(async {
            let rt = RemoteRuntime::default();
            assert!(!rt.is_on().await);
            assert!(
                rt.start_pairing(Role::Viewer).await.is_err(),
                "off: no pairing"
            );
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            assert!(rt.is_on().await);
            assert_eq!(rt.host_id().await.map(|id| id.len()), Some(32));
            rt.turn_off().await;
            assert!(!rt.is_on().await);
            assert_eq!(rt.host_id().await, None);
            // Off already: nothing more to record.
            rt.turn_off().await;
            assert_eq!(
                recorded(&records),
                [
                    AuditEvent::RemoteAccess { on: true },
                    AuditEvent::RemoteAccess { on: false },
                ]
            );
        });
    }

    #[test]
    fn a_device_pairs_through_the_runtime_from_the_qr_code() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            assert_eq!(rt.pairing_status().await, PairingStatus::Idle);

            let qr = rt
                .start_pairing(Role::Controller)
                .await
                .expect("pairing")
                .to_qr_text();
            assert!(matches!(
                rt.pairing_status().await,
                PairingStatus::Waiting {
                    role: Role::Controller,
                    ..
                }
            ));
            let scanned = PairingInvite::from_qr_text(&qr).expect("reads");
            let phone = Device::bind(&LinkConfig {
                bind: loopback(),
                ..LinkConfig::new([2; 32])
            })
            .await
            .expect("binds");
            let pairing = phone
                .pair(
                    host_addr(&scanned).expect("addr"),
                    &scanned.secret,
                    "Test phone",
                )
                .await
                .expect("proof accepted");

            // The person is asked for the code once the device took it.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !matches!(
                rt.pairing_status().await,
                PairingStatus::CodeWanted {
                    role: Role::Controller,
                    ref device_name,
                    ..
                } if device_name == "Test phone"
            ) {
                assert!(std::time::Instant::now() < deadline, "no code asked for");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(*names.lock().expect("lock"), ["Test phone"]);

            let code = pairing.code().to_string();
            let store_for = Arc::clone(&store);
            let rt_for = Arc::clone(&rt);
            let (outcome, answer) = tokio::join!(
                async move {
                    rt_for
                        .enter_code(&code, "Test Mac", |id, name, role| {
                            store_for
                                .0
                                .lock()
                                .expect("lock")
                                .insert(id, (name.to_string(), role));
                            true
                        })
                        .await
                },
                pairing.finish()
            );
            assert_eq!(
                outcome,
                Ok(CodeOutcome::Paired {
                    device: phone.id(),
                    name: "Test phone".into(),
                    role: Role::Controller
                })
            );
            assert_eq!(answer, Ok("Test Mac".to_string()));
            assert_eq!(store.role(&phone.id()), Some(Role::Controller));
            assert_eq!(rt.pairing_status().await, PairingStatus::Idle);
            assert_eq!(
                recorded(&records),
                [
                    AuditEvent::RemoteAccess { on: true },
                    AuditEvent::PairingStarted {
                        role: Role::Controller
                    },
                    AuditEvent::PairingAsked {
                        device: phone.id(),
                        name: "Test phone".into(),
                        by_account: false,
                    },
                    AuditEvent::Paired {
                        device: phone.id(),
                        name: "Test phone".into(),
                        role: Role::Controller,
                    },
                ]
            );
        });
    }

    /// A relay account that lists `devices`.
    struct Account(Vec<EndpointId>);

    impl crate::host::AccountDevices for Account {
        fn lists(
            &self,
            device: EndpointId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>> {
            let listed = self.0.contains(&device);
            Box::pin(async move { listed })
        }
    }

    async fn phone(key: u8) -> Device {
        Device::bind(&LinkConfig {
            bind: loopback(),
            ..LinkConfig::new([key; 32])
        })
        .await
        .expect("binds")
    }

    /// Wait until the person was asked for `count` codes.
    async fn until_asked_for_codes(names: &Arc<StdMutex<Vec<String>>>, count: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while names.lock().expect("lock").len() < count {
            assert!(std::time::Instant::now() < deadline, "no code asked for");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    async fn host_addr_of(rt: &RemoteRuntime) -> iroh::EndpointAddr {
        let invite = rt.start_pairing(Role::Viewer).await.expect("on");
        rt.stop_pairing().await;
        host_addr(&invite).expect("addr")
    }

    #[test]
    fn a_device_on_the_relay_account_pairs_without_a_qr_code_once_its_code_is_typed() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            rt.turn_on(setup(&store, &names).await).await.expect("on");
            let addr = host_addr_of(&rt).await;
            let phone = phone(2).await;
            rt.allow_account_pairing(Some(Arc::new(Account(vec![phone.id()]))))
                .await;

            let pairing = phone
                .pair_by_account(addr, "Test phone")
                .await
                .expect("asked");
            assert_eq!(pairing.role(), Role::Controller);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !matches!(
                rt.pairing_status().await,
                PairingStatus::CodeWanted { ref device_name, .. } if device_name == "Test phone"
            ) {
                assert!(std::time::Instant::now() < deadline, "no code asked for");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let code = pairing.code().to_string();
            let store_for = Arc::clone(&store);
            let rt_for = Arc::clone(&rt);
            let (outcome, answer) = tokio::join!(
                async move {
                    rt_for
                        .enter_code(&code, "Test Mac", |id, name, role| {
                            store_for
                                .0
                                .lock()
                                .expect("lock")
                                .insert(id, (name.to_string(), role));
                            true
                        })
                        .await
                },
                pairing.finish()
            );
            assert_eq!(
                outcome,
                Ok(CodeOutcome::Paired {
                    device: phone.id(),
                    name: "Test phone".into(),
                    role: Role::Controller
                })
            );
            assert_eq!(answer, Ok("Test Mac".to_string()));
        });
    }

    #[test]
    fn an_account_pairing_leaves_a_pairing_another_device_took() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            let scanned = rt.start_pairing(Role::Viewer).await.expect("on");
            let first = phone(2).await;
            let other = phone(4).await;
            rt.allow_account_pairing(Some(Arc::new(Account(vec![other.id()]))))
                .await;
            let pairing = first
                .pair(
                    host_addr(&scanned).expect("addr"),
                    &scanned.secret,
                    "Test phone",
                )
                .await
                .expect("proof accepted");
            until_asked_for_codes(&names, 1).await;

            // The person is about to type the first device's code.
            assert!(matches!(
                other
                    .pair_by_account(host_addr(&scanned).expect("addr"), "Other phone")
                    .await,
                Err(crate::LinkError::Refused(RefuseReason::NotPaired))
            ));
            until_recorded(
                &records,
                &AuditEvent::DialRefused {
                    device: other.id(),
                    why: DialRefusal::PairingBusy,
                },
            )
            .await;
            assert_eq!(
                *names.lock().expect("lock"),
                ["Test phone"],
                "the person is asked for the first device's code only"
            );
            let code = pairing.code().to_string();
            let outcome = rt.enter_code(&code, "Test Mac", |_, _, _| true).await;
            assert!(
                matches!(outcome, Ok(CodeOutcome::Paired { device, .. }) if device == first.id()),
                "the first device's pairing still stands: {outcome:?}"
            );
        });
    }

    #[test]
    fn a_device_that_keeps_asking_to_pair_by_account_is_refused_past_the_limit() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            let addr = host_addr_of(&rt).await;
            let phone = phone(2).await;
            rt.allow_account_pairing(Some(Arc::new(Account(vec![phone.id()]))))
                .await;
            for _ in 0..crate::host::ACCOUNT_ASKS_PER_MINUTE {
                phone
                    .pair_by_account(addr.clone(), "Test phone")
                    .await
                    .expect("asked");
            }
            assert!(matches!(
                phone.pair_by_account(addr, "Test phone").await,
                Err(crate::LinkError::Refused(RefuseReason::NotPaired))
            ));
            until_recorded(
                &records,
                &AuditEvent::DialRefused {
                    device: phone.id(),
                    why: DialRefusal::AskedTooOften,
                },
            )
            .await;
            until_asked_for_codes(&names, crate::host::ACCOUNT_ASKS_PER_MINUTE as usize).await;
            assert_eq!(
                names.lock().expect("lock").len(),
                crate::host::ACCOUNT_ASKS_PER_MINUTE as usize,
                "the person isn't asked for one more code"
            );
        });
    }

    #[test]
    fn a_pairing_whose_device_went_away_gives_way_to_an_account_pairing() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            rt.turn_on(setup(&store, &names).await).await.expect("on");
            let addr = host_addr_of(&rt).await;
            let first = phone(2).await;
            let other = phone(4).await;
            rt.allow_account_pairing(Some(Arc::new(Account(vec![first.id(), other.id()]))))
                .await;
            let asked = first
                .pair_by_account(addr.clone(), "First phone")
                .await
                .expect("asked");
            until_asked_for_codes(&names, 1).await;
            // The first device's app is closed before its code is typed.
            drop(asked);
            let mut taken = false;
            for _ in 0..4 {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                if other
                    .pair_by_account(addr.clone(), "Other phone")
                    .await
                    .is_ok()
                {
                    taken = true;
                    break;
                }
            }
            assert!(
                taken,
                "the other device isn't kept waiting for a pairing no one holds"
            );
        });
    }

    #[test]
    fn a_stranger_who_keeps_asking_doesnt_keep_the_accounts_own_device_from_pairing() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            let addr = host_addr_of(&rt).await;
            let phone = phone(2).await;
            let stranger = self::phone(3).await;
            rt.allow_account_pairing(Some(Arc::new(Account(vec![phone.id()]))))
                .await;
            for _ in 0..=crate::host::ACCOUNT_ASKS_PER_MINUTE {
                assert!(stranger
                    .pair_by_account(addr.clone(), "Stranger")
                    .await
                    .is_err());
            }
            // Its own asks are what the stranger used up, no one else's.
            until_recorded(
                &records,
                &AuditEvent::DialRefused {
                    device: stranger.id(),
                    why: DialRefusal::AskedTooOften,
                },
            )
            .await;
            phone
                .pair_by_account(addr, "Test phone")
                .await
                .expect("the account's own device is taken up");
        });
    }

    #[test]
    fn a_device_the_relay_account_doesnt_list_is_refused_and_nothing_is_asked() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            let addr = host_addr_of(&rt).await;
            let stranger = phone(3).await;

            // No account pairing at all: the pair protocol isn't even offered.
            assert!(stranger
                .pair_by_account(addr.clone(), "Stranger")
                .await
                .is_err());

            rt.allow_account_pairing(Some(Arc::new(Account(vec![[9; 32]]))))
                .await;
            assert!(matches!(
                stranger.pair_by_account(addr, "Stranger").await,
                Err(crate::LinkError::Refused(RefuseReason::NotPaired))
            ));
            assert_eq!(rt.pairing_status().await, PairingStatus::Idle);
            assert!(
                names.lock().expect("lock").is_empty(),
                "the person isn't asked"
            );
            until_recorded(
                &records,
                &AuditEvent::DialRefused {
                    device: stranger.id(),
                    why: DialRefusal::NotOnAccount,
                },
            )
            .await;
        });
    }

    #[test]
    fn a_device_that_keeps_reconnecting_cant_fill_the_log_with_its_links() {
        run(async {
            let rt = RemoteRuntime::default();
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            let phone = phone(2).await;
            store
                .0
                .lock()
                .expect("lock")
                .insert(phone.id(), ("Test phone".into(), Role::Viewer));
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            let addr = host_addr_of(&rt).await;
            for _ in 0..LINK_RECORDS_PER_MINUTE + 5 {
                phone.connect(addr.clone()).await.expect("links").close();
            }
            until_recorded(&records, &AuditEvent::LinkedTooOften { device: phone.id() }).await;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let links = recorded(&records)
                .iter()
                .filter(|event| matches!(event, AuditEvent::DeviceConnected { .. }))
                .count();
            assert_eq!(links, LINK_RECORDS_PER_MINUTE as usize);
            let closed = recorded(&records)
                .iter()
                .filter(|event| matches!(event, AuditEvent::DeviceDisconnected { .. }))
                .count();
            assert!(closed <= links, "only recorded links are recorded closing");
        });
    }

    #[test]
    fn a_device_is_gone_only_when_its_last_link_closes() {
        run(async {
            let rt = RemoteRuntime::default();
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            let gone = Arc::new(StdMutex::new(Vec::new()));
            let told = Arc::clone(&gone);
            let phone = phone(2).await;
            store
                .0
                .lock()
                .expect("lock")
                .insert(phone.id(), ("Test phone".into(), Role::Controller));
            rt.turn_on(HostSetup {
                on_device_gone: Arc::new(move |device| told.lock().expect("lock").push(device)),
                ..setup_recording(&store, &names, &records).await
            })
            .await
            .expect("on");
            let addr = host_addr_of(&rt).await;
            let disconnects = || {
                recorded(&records)
                    .iter()
                    .filter(|event| matches!(event, AuditEvent::DeviceDisconnected { .. }))
                    .count()
            };
            let until_disconnects = |count: usize| async move {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while disconnects() < count {
                    assert!(std::time::Instant::now() < deadline, "no link closed");
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            };

            // It came back on a new link (another network) before the old
            // one was seen to be dead.
            let old = phone.connect(addr.clone()).await.expect("links");
            let new = phone.connect(addr).await.expect("links again");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while recorded(&records)
                .iter()
                .filter(|event| matches!(event, AuditEvent::DeviceConnected { .. }))
                .count()
                < 2
            {
                assert!(std::time::Instant::now() < deadline, "the host took both");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            old.close();
            until_disconnects(1).await;
            assert!(
                gone.lock().expect("lock").is_empty(),
                "still here on its new link: nothing it holds is given back"
            );
            new.close();
            until_disconnects(2).await;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while gone.lock().expect("lock").is_empty() {
                assert!(std::time::Instant::now() < deadline, "never told it went");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(*gone.lock().expect("lock"), [phone.id()]);
        });
    }

    #[test]
    fn a_pairing_connection_that_says_nothing_is_dropped_and_recorded() {
        run(async {
            let rt = RemoteRuntime::default();
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            let invite = rt.start_pairing(Role::Viewer).await.expect("on");
            let silent = phone(5).await;
            // It holds one of the few places a pairing has, and says nothing.
            let held = silent
                .dial_pair_for_tests(host_addr(&invite).expect("addr"))
                .await
                .expect("dials");
            let closed = tokio::time::timeout(
                crate::host::PAIR_REQUEST_WITHIN + std::time::Duration::from_secs(5),
                held.closed(),
            )
            .await;
            assert!(closed.is_ok(), "the host lets go of it");
            until_recorded(
                &records,
                &AuditEvent::DialRefused {
                    device: silent.id(),
                    why: DialRefusal::BadPairRequest,
                },
            )
            .await;
        });
    }

    #[test]
    fn a_device_that_isnt_paired_is_refused_and_recorded() {
        run(async {
            let rt = RemoteRuntime::default();
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            let addr = host_addr_of(&rt).await;
            let stranger = phone(3).await;
            // The dial may open before the host closes it; either way no
            // stream is ever served.
            if let Ok(link) = stranger.connect(addr).await {
                let _ = link.closed().await;
            }
            until_recorded(
                &records,
                &AuditEvent::DialRefused {
                    device: stranger.id(),
                    why: DialRefusal::NotPaired,
                },
            )
            .await;
        });
    }

    #[test]
    fn a_paired_device_that_disconnects_is_reported_gone() {
        run(async {
            let rt = RemoteRuntime::default();
            let store = Arc::new(Store::default());
            let phone = Device::bind(&LinkConfig {
                bind: loopback(),
                ..LinkConfig::new([2; 32])
            })
            .await
            .expect("binds");
            store
                .0
                .lock()
                .expect("lock")
                .insert(phone.id(), ("Test phone".into(), Role::Controller));
            let names = Arc::new(StdMutex::new(Vec::new()));
            let gone = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            let mut with_gone = setup_recording(&store, &names, &records).await;
            let noted = Arc::clone(&gone);
            with_gone.on_device_gone = Arc::new(move |id| noted.lock().expect("lock").push(id));
            rt.turn_on(with_gone).await.expect("on");
            let qr = rt
                .start_pairing(Role::Viewer)
                .await
                .expect("pairing")
                .to_qr_text();
            let host = host_addr(&PairingInvite::from_qr_text(&qr).expect("reads")).expect("addr");
            rt.stop_pairing().await;

            let link = phone.connect(host).await.expect("connects");
            let (mut out, incoming) = link.open_stream().await.expect("control");
            out.send(&kriyon_remote::message::FromDevice::Resync)
                .await
                .expect("sends");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            assert!(gone.lock().expect("lock").is_empty(), "still connected");
            drop((out, incoming));
            phone.close().await;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while gone.lock().expect("lock").is_empty() {
                assert!(std::time::Instant::now() < deadline, "never reported gone");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(*gone.lock().expect("lock"), vec![phone.id()]);
            let links: Vec<AuditEvent> = recorded(&records)
                .into_iter()
                .filter(|event| {
                    matches!(
                        event,
                        AuditEvent::DeviceConnected { .. } | AuditEvent::DeviceDisconnected { .. }
                    )
                })
                .collect();
            assert_eq!(
                links,
                [
                    AuditEvent::DeviceConnected {
                        device: phone.id(),
                        role: Role::Controller,
                    },
                    AuditEvent::DeviceDisconnected { device: phone.id() },
                ]
            );
        });
    }

    #[test]
    fn a_pairing_shows_its_deadline_and_expires_after_five_minutes() {
        run(async {
            let rt = RemoteRuntime::default();
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            rt.turn_on(setup(&store, &names).await).await.expect("on");
            let before = now_ms();
            rt.start_pairing(Role::Viewer).await.expect("pairing");
            let PairingStatus::Waiting { expires_at_ms, .. } = rt.pairing_status().await else {
                panic!("waiting");
            };
            let five_min = 5 * 60 * 1000;
            // The host's own deadline, read back through its time left: within
            // a second of five minutes from when the pairing started.
            assert!((before + five_min - 1000..=now_ms() + five_min).contains(&expires_at_ms));
            let valid = kriyon_remote::link_policy::PAIRING_VALID_FOR;
            assert!(matches!(
                rt.pairing_status_after(valid.saturating_sub(std::time::Duration::from_secs(1)))
                    .await,
                PairingStatus::Waiting { .. }
            ));
            assert_eq!(rt.pairing_status_after(valid).await, PairingStatus::Expired);
            rt.stop_pairing().await;
            assert_eq!(rt.pairing_status().await, PairingStatus::Idle);
        });
    }

    /// A device took the pairing and the person never typed its code: when
    /// the pairing's time is up the device is told and its connection
    /// closed, instead of being left waiting on a link nothing will answer.
    #[test]
    fn a_device_whose_code_was_never_typed_is_refused_when_the_pairing_expires() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            rt.turn_on(setup(&store, &names).await).await.expect("on");
            // A pairing with half a second left of its five minutes.
            let nearly_over = kriyon_remote::link_policy::PAIRING_VALID_FOR
                .saturating_sub(std::time::Duration::from_millis(500));
            let started = std::time::Instant::now()
                .checked_sub(nearly_over)
                .expect("a clock five minutes old");
            let qr = rt
                .start_pairing_from(Role::Viewer, started)
                .await
                .expect("pairing")
                .to_qr_text();
            let scanned = PairingInvite::from_qr_text(&qr).expect("reads");
            let phone = Device::bind(&LinkConfig {
                bind: loopback(),
                ..LinkConfig::new([2; 32])
            })
            .await
            .expect("binds");
            let pairing = phone
                .pair(
                    host_addr(&scanned).expect("addr"),
                    &scanned.secret,
                    "Test phone",
                )
                .await
                .expect("proof accepted");
            let told = tokio::time::timeout(std::time::Duration::from_secs(5), pairing.finish())
                .await
                .expect("told when the time is up, not left waiting");
            assert_eq!(
                told,
                Err(crate::LinkError::Refused(RefuseReason::NotPaired))
            );
            // The attempt is let go (its place among the pairing links
            // with it); the person still sees that it expired.
            assert_eq!(rt.pairing_status().await, PairingStatus::Expired);
            let running = rt.running.lock().await;
            let running = running.as_ref().expect("on");
            assert!(running.pairing.lock().await.attempt.is_none());
        });
    }

    #[test]
    fn three_wrong_codes_leave_the_pairing_burned_until_the_person_starts_again() {
        run(async {
            let rt = Arc::new(RemoteRuntime::default());
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            let qr = rt
                .start_pairing(Role::Viewer)
                .await
                .expect("pairing")
                .to_qr_text();
            let scanned = PairingInvite::from_qr_text(&qr).expect("reads");
            let phone = Device::bind(&LinkConfig {
                bind: loopback(),
                ..LinkConfig::new([2; 32])
            })
            .await
            .expect("binds");
            let pairing = phone
                .pair(
                    host_addr(&scanned).expect("addr"),
                    &scanned.secret,
                    "Test phone",
                )
                .await
                .expect("proof accepted");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !matches!(rt.pairing_status().await, PairingStatus::CodeWanted { .. }) {
                assert!(std::time::Instant::now() < deadline, "no code asked for");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let rt_for = Arc::clone(&rt);
            let (outcomes, _answer) = tokio::join!(
                async move {
                    let mut outcomes = Vec::new();
                    for wrong in ["000000", "000001", "000002"] {
                        outcomes.push(
                            rt_for
                                .enter_code(wrong, "Test Mac", |_, _, _| -> bool {
                                    panic!("nothing stored")
                                })
                                .await,
                        );
                    }
                    outcomes
                },
                pairing.finish()
            );
            assert_eq!(
                outcomes,
                [
                    Ok(CodeOutcome::Wrong { tries_left: 2 }),
                    Ok(CodeOutcome::Wrong { tries_left: 1 }),
                    Ok(CodeOutcome::Burned),
                ]
            );
            assert_eq!(rt.pairing_status().await, PairingStatus::Burned);
            let device = phone.id();
            assert_eq!(
                recorded(&records)[3..],
                [
                    AuditEvent::PairingWrongCode {
                        device,
                        tries_left: 2
                    },
                    AuditEvent::PairingWrongCode {
                        device,
                        tries_left: 1
                    },
                    AuditEvent::PairingBurned { device },
                ]
            );
            rt.start_pairing(Role::Viewer).await.expect("again");
            assert!(matches!(
                rt.pairing_status().await,
                PairingStatus::Waiting { .. }
            ));
        });
    }

    #[test]
    fn a_code_with_no_device_waiting_pairs_nothing() {
        run(async {
            let rt = RemoteRuntime::default();
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            rt.turn_on(setup(&store, &names).await).await.expect("on");
            rt.start_pairing(Role::Viewer).await.expect("pairing");
            assert_eq!(
                rt.enter_code("123456", "Test Mac", |_, _, _| -> bool {
                    panic!("nothing stored")
                })
                .await,
                Ok(CodeOutcome::NoAttempt)
            );
            rt.stop_pairing().await;
            assert_eq!(rt.pairing_status().await, PairingStatus::Idle);
        });
    }

    #[test]
    fn stopping_a_pairing_is_recorded_only_when_one_was_up() {
        run(async {
            let rt = RemoteRuntime::default();
            let store = Arc::new(Store::default());
            let names = Arc::new(StdMutex::new(Vec::new()));
            let records = Records::default();
            rt.turn_on(setup_recording(&store, &names, &records).await)
                .await
                .expect("on");
            rt.stop_pairing().await;
            rt.start_pairing(Role::Viewer).await.expect("pairing");
            rt.stop_pairing().await;
            rt.stop_pairing().await;
            assert_eq!(
                recorded(&records)[1..],
                [
                    AuditEvent::PairingStarted { role: Role::Viewer },
                    AuditEvent::PairingStopped,
                ]
            );
        });
    }
}
