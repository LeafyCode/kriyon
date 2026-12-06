//! A speed probe for remote access: the phone's own link code (the device
//! runtime the phone app runs), timing what a person waits for, so we can
//! set targets and fix the slowest first. Never part of the app.
//!
//! ```sh
//! cargo run -p kriyon-remote-link --example speed_probe -- <invite-file> [rounds] [session]
//! ```
//!
//! It pairs with the computer in the invite (a running `dev_host`, or the
//! desktop app's pairing code): type the six digits it prints there. Then,
//! each round, it starts as an app does from cold (a new endpoint), and
//! times: connected, the session list, a session's first readable page, one
//! older page, its first screen and its earlier output (the newest part, as
//! a phone shows first, then all of it). It prints each
//! step's median and slowest, and the path the link took (direct or relay).
//! Nothing of the session is kept or printed.
//!
//! Through our relay: `KRIYON_DEV_SECRET`, `KRIYON_RELAY_URL` and
//! `KRIYON_RELAY_PASS`, as `relay_pass new` prints them (kriyon-relay-client's
//! example), give it a registered device key and its pass. With
//! `KRIYON_PROBE_RELAY_ONLY=1` too, it listens on loopback alone, so no direct
//! path can form and every byte goes through the relay.
//! `KRIYON_PROBE_GAP_SECS` waits that long between rounds (the relay's speed
//! cap refills its burst in about 10 s).

use std::sync::Arc;
use std::time::{Duration, Instant};

use kriyon_remote::device_view::{EntriesEvent, HostView, LinkFacts, LinkPath, LinkState};
use kriyon_remote::message::EndpointId;
use kriyon_remote_link::device_runtime::{
    screen_frame, DeviceEvents, DeviceRuntime, HostEntry, ScreenView, SessionView,
};
use kriyon_remote_link::endpoint::{bind, generate_secret_key};
use kriyon_remote_link::{LinkConfig, RelayAccess};
use tokio::sync::watch;

/// The longest any one step may take before the round counts as failed.
const PATIENCE: Duration = Duration::from_secs(30);

/// What the probe has heard: the link, the path, the session ids.
#[derive(Clone, Debug, Default)]
struct Heard {
    state: Option<LinkState>,
    path: Option<LinkPath>,
    sessions: Vec<String>,
}

struct Events(watch::Sender<Heard>);

impl DeviceEvents for Events {
    fn host_changed(&self, _host: EndpointId, link: &LinkFacts, view: &HostView) {
        self.0.send_replace(Heard {
            state: Some(link.state),
            path: link.path,
            sessions: view.sessions.iter().map(|s| s.id.clone()).collect(),
        });
    }
}

/// Wait until `check` holds for what was heard, or say which step timed out.
async fn until(
    heard: &mut watch::Receiver<Heard>,
    step: &str,
    check: impl Fn(&Heard) -> bool,
) -> Result<(), String> {
    tokio::time::timeout(PATIENCE, heard.wait_for(|h| check(h)))
        .await
        .map_err(|_| format!("{step}: no answer in {PATIENCE:?}"))?
        .map(|_| ())
        .map_err(|_| format!("{step}: the link went"))
}

/// One step's times across the rounds.
#[derive(Default)]
struct Step {
    name: &'static str,
    times: Vec<Duration>,
}

impl Step {
    fn line(&mut self) -> String {
        self.times.sort();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        match (self.times.get(self.times.len() / 2), self.times.last()) {
            (Some(median), Some(slowest)) => format!(
                "{:<22} median {:>7.1} ms   slowest {:>7.1} ms   ({} rounds)",
                self.name,
                ms(*median),
                ms(*slowest),
                self.times.len()
            ),
            _ => format!("{:<22} no rounds", self.name),
        }
    }
}

/// The steps a round times, in order.
const STEPS: [&str; 7] = [
    "connected",
    "session list",
    "first readable page",
    "one older page",
    "first screen",
    "earlier output, newest",
    "earlier output, all",
];

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The device key: the registered one the relay's pass is for, or a new one.
fn device_key() -> [u8; 32] {
    let Some(text) = env("KRIYON_DEV_SECRET") else {
        return generate_secret_key();
    };
    let bytes: Vec<u8> = (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("KRIYON_DEV_SECRET is hex"))
        .collect();
    bytes.try_into().expect("KRIYON_DEV_SECRET is 32 bytes")
}

async fn endpoint(key: [u8; 32]) -> iroh::Endpoint {
    let mut config = LinkConfig::new(key);
    if let (Some(url), Some(pass)) = (env("KRIYON_RELAY_URL"), env("KRIYON_RELAY_PASS")) {
        config.relay = Some(RelayAccess {
            url: url.parse().expect("KRIYON_RELAY_URL is a url"),
            pass,
        });
    }
    if env("KRIYON_PROBE_RELAY_ONLY").as_deref() == Some("1") {
        // Loopback alone: no direct path to another computer can form.
        config.bind = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0));
    }
    bind(&config, Vec::new()).await.expect("an endpoint binds")
}

/// How long a session's earlier output takes: the newest part, as a phone
/// shows first; then all of it.
async fn earlier_output(
    rt: &DeviceRuntime,
    host: &EndpointId,
    session: &str,
) -> Result<Vec<Duration>, String> {
    let mut times = Vec::new();
    for newest in [true, false] {
        let at = Instant::now();
        rt.earlier_output(host, session, newest)
            .await
            .map_err(|e| format!("earlier output: {e:?}"))?;
        times.push(at.elapsed());
    }
    Ok(times)
}

/// One round from cold: a new endpoint, connect, read, page, screen,
/// earlier output; each step's time since the one before.
async fn round(
    rt: &DeviceRuntime,
    key: [u8; 32],
    host: &HostEntry,
    wanted: Option<&str>,
    view_seq: &mut u64,
) -> Result<(Vec<Duration>, Option<LinkPath>), String> {
    let mut times = Vec::new();
    let start = Instant::now();
    rt.rebind(endpoint(key).await).await;
    let (tx, mut heard) = watch::channel(Heard::default());
    rt.connect(host.clone(), Arc::new(Events(tx)))
        .await
        .map_err(|e| format!("connect: {e}"))?;
    until(&mut heard, "connected", |h| {
        h.state == Some(LinkState::Connected)
    })
    .await?;
    times.push(start.elapsed());
    let at = Instant::now();
    until(&mut heard, "session list", |h| !h.sessions.is_empty()).await?;
    times.push(at.elapsed());
    let session = {
        let h = heard.borrow();
        wanted
            .map(str::to_string)
            .filter(|w| h.sessions.contains(w))
            .unwrap_or_else(|| h.sessions[0].clone())
    };

    // The readable view's first page.
    // Pages seen, and the older entries the last one held.
    let (pages, mut page) = watch::channel((0usize, 0usize));
    let at = Instant::now();
    *view_seq += 1;
    rt.set_view(
        &host.id,
        &session,
        *view_seq,
        SessionView::Open {
            screen: ScreenView::Off,
            entries: Some(Arc::new(move |event| {
                if let EntriesEvent::Entries(_, older) = event {
                    pages.send_modify(|(n, old)| {
                        *n += 1;
                        *old = older.entries.len();
                    });
                }
            })),
        },
    )
    .await
    .map_err(|e| format!("open: {e:?}"))?;
    tokio::time::timeout(PATIENCE, page.wait_for(|(n, _)| *n > 0))
        .await
        .map_err(|_| "first readable page: no answer".to_string())?
        .map_err(|_| "first readable page: gone".to_string())?;
    times.push(at.elapsed());

    // One older page, timed until it shows; none when the session is short.
    let at = Instant::now();
    let had = page.borrow().1;
    let asked = rt
        .load_older(&host.id, &session)
        .await
        .map_err(|e| format!("older page: {e:?}"))?;
    if asked {
        tokio::time::timeout(PATIENCE, page.wait_for(|(_, old)| *old > had))
            .await
            .map_err(|_| "one older page: no answer".to_string())?
            .map_err(|_| "one older page: gone".to_string())?;
        times.push(at.elapsed());
    } else {
        times.push(Duration::MAX);
    }

    // Its screen, from a fresh snapshot.
    let (frames, mut frame) = watch::channel(0usize);
    let at = Instant::now();
    *view_seq += 1;
    rt.set_view(
        &host.id,
        &session,
        *view_seq,
        SessionView::Open {
            screen: ScreenView::Fresh(Arc::new(move |event| {
                if screen_frame(&event).is_some() {
                    frames.send_modify(|n| *n += 1);
                }
            })),
            entries: None,
        },
    )
    .await
    .map_err(|e| format!("screen: {e:?}"))?;
    tokio::time::timeout(PATIENCE, frame.wait_for(|n| *n > 0))
        .await
        .map_err(|_| "first screen: no answer".to_string())?
        .map_err(|_| "first screen: gone".to_string())?;
    times.push(at.elapsed());

    times.extend(earlier_output(rt, &host.id, &session).await?);

    let path = heard.borrow().path;
    *view_seq += 1;
    let _ = rt
        .set_view(&host.id, &session, *view_seq, SessionView::Closed)
        .await;
    rt.disconnect(&host.id).await;
    Ok((times, path))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(invite_file) = args.first() else {
        eprintln!("usage: speed_probe <invite-file> [rounds] [session]");
        std::process::exit(2);
    };
    let rounds: usize = args.get(1).and_then(|n| n.parse().ok()).unwrap_or(10);
    let wanted = args.get(2).cloned();
    let invite = std::fs::read_to_string(invite_file).expect("the invite file reads");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async move {
        let key = device_key();
        let rt = DeviceRuntime::default();
        rt.attach(endpoint(key).await).await;
        let pairing = rt
            .start_pairing(&invite, "Speed probe")
            .await
            .unwrap_or_else(|e| panic!("pairing: {e}"));
        println!("Type this code on the computer: {}", pairing.code);
        let host = HostEntry {
            id: pairing.invite.host_id,
            addr: kriyon_remote_link::invite::host_addr(&pairing.invite).expect("an address"),
        };
        let name = pairing.finish.finish().await.expect("the computer accepts");
        println!("Paired with {name}. {rounds} rounds:");

        let mut steps: Vec<Step> = STEPS
            .iter()
            .map(|name| Step {
                name,
                times: Vec::new(),
            })
            .collect();
        let mut paths = Vec::new();
        let mut seq = 0;
        let gap = env("KRIYON_PROBE_GAP_SECS")
            .and_then(|secs| secs.parse().ok())
            .map_or(Duration::ZERO, Duration::from_secs);
        for n in 1..=rounds {
            if n > 1 {
                tokio::time::sleep(gap).await;
            }
            match round(&rt, key, &host, wanted.as_deref(), &mut seq).await {
                Ok((times, path)) => {
                    for (step, time) in steps.iter_mut().zip(times) {
                        // MAX: nothing to time (no older page to load).
                        if time != Duration::MAX {
                            step.times.push(time);
                        }
                    }
                    paths.push(path);
                }
                Err(why) => println!("round {n} failed: {why}"),
            }
        }
        println!("path: {paths:?}");
        for step in &mut steps {
            println!("{}", step.line());
        }
    });
}
