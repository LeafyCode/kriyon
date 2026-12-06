//! The fault tests of the remote protocol spec, §11: each fault ends in the
//! behaviour the spec gives it, with no lost session and no replayed input.
//!
//! These run the real host side ([`kriyon_remote_link::host_runtime`] on a real host
//! endpoint, its daemon faked by the test) against the real device side
//! ([`DeviceRuntime`]) over loopback, and assert what the person sees: the
//! link's state, the screen, and what reached the PTY.
//!
//! Where each §11 fault is tested:
//!
//! | Fault | Test |
//! |---|---|
//! | Cut the network mid-stream | `a_link_cut_mid_stream_reconnects_and_redraws_without_replaying_input` |
//! | Sleep and wake the host | `a_host_asleep_past_the_heartbeat_shows_lost_then_recovers` |
//! | Kill and restart the relay | `relay.rs`: `a_relay_restarted_mid_session_is_reconnected_through`, on a local iroh relay with the pass check |
//! | Crash the host mid-write | `a_host_that_crashed_mid_write_comes_back_with_nothing_replayed` |
//! | A slow device beside a fast one | `host_runtime::serve::a_slow_device_skips_ahead_while_a_fast_one_follows`, `fanout::a_slow_device_skips_ahead_alone` |
//! | A device that never reads its control stream | `a_device_that_never_reads_its_control_stream_is_closed_too_slow` |
//! | A stale epoch after a takeover | `host_runtime::serve::typing_from_before_another_device_took_over_is_refused`, `authorize::input_for_an_old_run_or_epoch_is_stale` |
//! | Input buffered across a reconnect | the cut, sleep and crash tests here, `host_runtime::serve::a_device_that_drops_gives_control_back_to_the_host`, `host_runtime::serve::a_device_that_reconnects_before_its_old_connection_goes_must_take_control_again` (since ADR-0063: the host holds it again) |
//! | A dialog after `seen_seq` | `host_runtime::serve::typing_from_before_a_dialog_appeared_is_refused`, `writer::a_dialog_that_appeared_before_the_write_makes_it_stale` |
//! | A resend of `StartSession` | not yet: remote starts are refused until `create_session` runs without the webview |
//! | An oversize length prefix | `an_oversize_length_ends_that_stream_and_nothing_else`, `codec::a_length_over_the_direction_limit_fails_from_the_header_alone` |
//! | A zstd bomb | `compress::a_small_frame_that_unpacks_past_the_cap_is_refused`, `device_view::a_frame_that_does_not_unpack_asks_for_a_snapshot` |
//! | An unknown message | `an_unknown_message_is_refused_and_the_link_goes_on`, `codec::an_unknown_tag_is_skipped_and_the_next_message_still_reads` |
//! | A device removed while connected | `a_device_removed_while_watching_shows_removed_and_stops` |
//! | A leaked pairing QR used first | `loopback::a_phone_that_lost_the_race_to_a_leaked_qr_shows_no_code` |
//!
//! Each runs in a few seconds: the device counts the host lost after
//! [`LOST_AFTER`] here, not the spec's 40 s.

use kriyon_remote::device_view::LinkState;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kriyon_remote::codec::Decoded;
use kriyon_remote::device_view::ScreenEvent;
use kriyon_remote::link_policy::CloseCode;
use kriyon_remote::message::{EndpointId, FromDevice, Holder, RefuseReason, Role, ToDevice};
use parking_lot::Mutex;

use kriyon_remote_link::device_runtime::{
    DeviceError, DeviceEvents, DeviceRuntime, EntriesSink, HostEntry, ScreenSink, ScreenView,
    SessionView, StartError, Timing,
};
use kriyon_remote_link::test_support::host_world::{
    answer, asked, device, next, on_loopback, run, wait_until, world, world_on, RecordingEvents,
    World,
};

/// How long the device here waits on a quiet host before it counts it lost.
const LOST_AFTER: Duration = Duration::from_millis(600);

/// How long a test waits for something before it fails.
const PATIENCE: Duration = Duration::from_secs(10);

/// The host's heartbeat, from the test, which can stop it (the host asleep).
/// Stops for good when dropped.
struct Beats {
    asleep: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Beats {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Beats {
    fn start(world: &World) -> Self {
        let asleep = Arc::new(AtomicBool::new(false));
        let quiet = Arc::clone(&asleep);
        let serve = world.serve.clone();
        let task = tokio::spawn(async move {
            let mut at = 0;
            loop {
                if !quiet.load(Ordering::Relaxed) {
                    at += 100;
                    serve.heartbeat(at);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        Self { asleep, task }
    }

    fn sleep(&self) {
        self.asleep.store(true, Ordering::Relaxed);
    }

    fn wake(&self) {
        self.asleep.store(false, Ordering::Relaxed);
    }
}

/// This computer as a device of the world's host: what the person sees is
/// the link's state and the host view (`seen`), and the open session's
/// screen.
struct Phone {
    rt: DeviceRuntime,
    me: EndpointId,
    host: EndpointId,
    seen: Arc<RecordingEvents>,
    screen: Arc<Mutex<Vec<ScreenEvent>>>,
    /// The next view's number: each asked after the last.
    seq: AtomicU64,
}

impl Phone {
    /// A paired phone of `role`, connected to `world`.
    async fn connect(world: &World, key: u8, role: Role) -> Self {
        let rt = DeviceRuntime::with_timing(Timing {
            lost_after: LOST_AFTER,
            tick: Duration::from_millis(50),
        });
        let me = on_loopback(&rt, [key; 32]).await;
        world.fake.paired.lock().insert(me, role);
        let seen = Arc::new(RecordingEvents::default());
        let host = world.host.id();
        rt.connect(
            HostEntry {
                id: host,
                addr: world.host.addr(),
            },
            Arc::clone(&seen) as Arc<dyn DeviceEvents>,
        )
        .await
        .expect("connects");
        let phone = Self {
            rt,
            me,
            host,
            seen,
            screen: Arc::default(),
            seq: AtomicU64::new(1),
        };
        phone.until_state(LinkState::Connected).await;
        phone
    }

    fn state(&self) -> Option<LinkState> {
        self.seen.state()
    }

    async fn until_state(&self, state: LinkState) {
        wait_until(&format!("{state:?}"), || self.state() == Some(state)).await;
    }

    /// Open session "s"; its screen events are kept in `seen.screen`.
    async fn open(&self) {
        self.view("s", true, None).await;
    }

    /// Ask for `session` open here, its screen a fresh one (`true`) or off,
    /// its entries read (to `entries`) or not. Never fails for a host
    /// paired here.
    async fn view(&self, session: &str, screen: bool, entries: Option<EntriesSink>) {
        let screen = if screen {
            ScreenView::Fresh(self.sink())
        } else {
            ScreenView::Off
        };
        self.ask(session, SessionView::Open { screen, entries })
            .await;
    }

    /// Ask for `session` open with its screen as it is now.
    async fn keep_screen(&self, session: &str, entries: Option<EntriesSink>) {
        let view = SessionView::Open {
            screen: ScreenView::Kept,
            entries,
        };
        self.ask(session, view).await;
    }

    /// Ask for `session` closed here.
    async fn close(&self, session: &str) {
        self.ask(session, SessionView::Closed).await;
    }

    async fn ask(&self, session: &str, view: SessionView) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        self.rt
            .set_view(&self.host, session, seq, view)
            .await
            .expect("a paired host's view is always taken");
    }

    /// Where this phone's screen events go.
    fn sink(&self) -> ScreenSink {
        let screen = Arc::clone(&self.screen);
        Arc::new(move |event| screen.lock().push(event))
    }

    /// Wait until the screen shows `bytes` as a whole new screen.
    async fn until_screen(&self, bytes: &[u8]) {
        wait_until(
            &format!("the screen {:?}", String::from_utf8_lossy(bytes)),
            || {
                self.screen.lock().iter().any(
                    |event| matches!(event, ScreenEvent::Screen { bytes: b, .. } if b == bytes),
                )
            },
        )
        .await;
    }

    fn holds_control(&self) -> bool {
        self.seen.last().is_some_and(|(_, view)| {
            view.control
                .get("s")
                .is_some_and(|control| control.holder == Holder::Device(self.me))
        })
    }

    async fn typed_ack(&self) {
        wait_until("a receipt", || {
            self.screen
                .lock()
                .iter()
                .any(|event| matches!(event, ScreenEvent::InputAck { written: true, .. }))
        })
        .await;
    }
}

/// Session "s" open on `phone`, showing `screen` from the fake daemon.
async fn watching(world: &World, phone: &Phone, screen: &[u8]) {
    phone.open().await;
    let id = asked(world).await;
    answer(world, id, screen);
    phone.until_screen(screen).await;
}

/// "Show earlier output": the phone asks, the host asks the session's
/// daemon, and the phone gets what scrolled past, at the session's width.
#[test]
fn a_phone_gets_a_sessions_earlier_output() {
    use kriyon_core::daemon::DaemonEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Arc::new(Phone::connect(&world, 3, Role::Viewer).await);
        watching(&world, &phone, b"now").await;
        let asking = Arc::clone(&phone);
        let earlier =
            tokio::spawn(async move { asking.rt.earlier_output(&asking.host, "s", false).await });
        wait_until("the daemon asked", || !world.history_asks.lock().is_empty()).await;
        let id = world.history_asks.lock()[0];
        let _ = world.serve.on_event(
            "s",
            DaemonEvent::History {
                id,
                bytes: b"earlier\r\n",
            },
        );
        let _ = world.serve.on_event("s", DaemonEvent::HistoryEnd { id });
        let earlier = earlier.await.expect("joined").expect("answered");
        assert_eq!(earlier.cols, 80);
        assert_eq!(earlier.bytes, b"earlier\r\n");
    });
}

/// A long session's earlier output: the newest part first, quickly, saying
/// how much older output there is; then all of it when the person asks.
#[test]
fn a_phone_gets_the_newest_earlier_output_first_then_all_when_asked() {
    use kriyon_core::daemon::DaemonEvent;
    use kriyon_remote::history::newest_history;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Arc::new(Phone::connect(&world, 3, Role::Viewer).await);
        watching(&world, &phone, b"now").await;
        let raw: Vec<u8> = (0..20_000)
            .flat_map(|i| format!("line {i:06} of the build\r\n").into_bytes())
            .collect();
        let answer_daemon = |n: usize| {
            let id = world.history_asks.lock()[n];
            let _ = world
                .serve
                .on_event("s", DaemonEvent::History { id, bytes: &raw });
            let _ = world.serve.on_event("s", DaemonEvent::HistoryEnd { id });
        };
        let asking = Arc::clone(&phone);
        let newest =
            tokio::spawn(async move { asking.rt.earlier_output(&asking.host, "s", true).await });
        wait_until("the daemon asked", || !world.history_asks.lock().is_empty()).await;
        answer_daemon(0);
        let newest = newest.await.expect("joined").expect("answered");
        let (want, older) = newest_history(&raw);
        assert_eq!(newest.bytes, want);
        assert_eq!(newest.older as usize, older);
        assert!(older > 0);

        let asking = Arc::clone(&phone);
        let all =
            tokio::spawn(async move { asking.rt.earlier_output(&asking.host, "s", false).await });
        wait_until("asked again", || world.history_asks.lock().len() > 1).await;
        answer_daemon(1);
        let all = all.await.expect("joined").expect("answered");
        assert_eq!(all.bytes, raw);
        assert_eq!(all.older, 0);
    });
}

#[test]
fn a_link_cut_mid_stream_reconnects_and_redraws_without_replaying_input() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        watching(&world, &phone, b"before").await;
        phone
            .rt
            .input(&phone.host, "s", b"a".to_vec())
            .await
            .expect("types");
        phone.typed_ack().await;

        // The connection drops mid-stream.
        world.host.reconnect(&phone.me);
        wait_until("the drop", || phone.state() != Some(LinkState::Connected)).await;
        assert!(
            phone
                .rt
                .input(&phone.host, "s", b"lost".to_vec())
                .await
                .is_err(),
            "typing is off while the link is down"
        );

        // It comes back by itself, and the open session is drawn afresh.
        phone.rt.wake();
        phone.until_state(LinkState::Connected).await;
        let id = asked(&world).await;
        answer(&world, id, b"after");
        phone.until_screen(b"after").await;

        // Nothing typed before the drop is sent again (ADR-0063: typing
        // needs nothing taken first).
        phone
            .rt
            .input(&phone.host, "s", b"b".to_vec())
            .await
            .expect("types");
        wait_until("the new typing", || {
            world.fake.typed.lock().as_slice() == b"ab"
        })
        .await;
        assert_eq!(
            world.fake.typed.lock().as_slice(),
            b"ab",
            "nothing replayed"
        );
    });
}

fn note(key: &str, text: &str) -> kriyon_core::readable::Keyed {
    kriyon_core::readable::Keyed {
        key: key.into(),
        kind: kriyon_remote::message::EntryKind::Note { text: text.into() },
    }
}

#[test]
fn a_phone_reading_entries_turns_the_screen_on_and_off_without_closing_the_session() {
    use kriyon_remote::device_view::EntriesEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        let seen: Arc<Mutex<Vec<EntriesEvent>>> = Arc::default();
        let into = Arc::clone(&seen);
        let entries: EntriesSink = Arc::new(move |event| into.lock().push(event));
        phone.view("s", false, Some(Arc::clone(&entries))).await;
        wait_until("the entries", || !seen.lock().is_empty()).await;
        assert!(world.asks.lock().is_empty(), "no screen asked for");
        // The terminal: the screen comes on the same stream.
        phone.view("s", true, Some(Arc::clone(&entries))).await;
        let id = asked(&world).await;
        answer(&world, id, b"the screen");
        phone.until_screen(b"the screen").await;
        // Back to reading: the session stays open, its entries go on.
        phone.view("s", false, Some(entries)).await;
        let before = seen.lock().len();
        *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B")]);
        wait_until("more entries", || seen.lock().len() > before).await;
        assert!(world.fake.onlooked.lock().contains("s"));
    });
}

/// Entries off behind the terminal, then on again: the phone asks from what
/// it kept, and shows every entry, those that came while it didn't read too.
#[test]
fn entries_read_again_after_the_terminal_show_all_of_them() {
    use kriyon_remote::device_view::EntriesEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        let seen: Arc<Mutex<Vec<EntriesEvent>>> = Arc::default();
        let into = Arc::clone(&seen);
        let entries: EntriesSink = Arc::new(move |event| into.lock().push(event));
        phone.view("s", false, Some(Arc::clone(&entries))).await;
        wait_until("the entries", || !seen.lock().is_empty()).await;
        // The terminal, entries off.
        phone.view("s", true, None).await;
        let id = asked(&world).await;
        answer(&world, id, b"the screen");
        phone.until_screen(b"the screen").await;
        *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B")]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Readable again.
        phone.view("s", false, Some(entries)).await;
        wait_until(
            "both entries",
            || matches!(seen.lock().last(), Some(EntriesEvent::Entries(all, _)) if all.len() == 2),
        )
        .await;
    });
}

/// A long session: the phone shows the newest 200 entries, then pages back
/// to the session's start, each page joined to the last.
#[test]
fn a_phone_pages_back_through_a_long_session_to_its_start() {
    use kriyon_remote::device_view::EntriesEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let all = (0..260)
            .map(|n| note(&format!("k{n}"), &format!("E{n}")))
            .collect();
        *world.fake.entries.lock() = Ok(all);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        let seen: Arc<Mutex<Vec<EntriesEvent>>> = Arc::default();
        let into = Arc::clone(&seen);
        phone
            .view(
                "s",
                false,
                Some(Arc::new(move |event| into.lock().push(event))),
            )
            .await;
        let older = |seen: &Mutex<Vec<EntriesEvent>>| match seen.lock().last() {
            Some(EntriesEvent::Entries(window, older)) => {
                Some((window.len(), older.entries.len(), older.more))
            }
            _ => None,
        };
        wait_until("the window, more to ask for", || {
            older(&seen) == Some((201, 0, true))
        })
        .await;
        assert!(phone.rt.load_older(&phone.host, "s").await.expect("asked"));
        wait_until("a page", || older(&seen) == Some((201, 50, true))).await;
        assert!(phone.rt.load_older(&phone.host, "s").await.expect("asked"));
        wait_until("the start", || older(&seen) == Some((201, 60, false))).await;
        assert!(
            !phone
                .rt
                .load_older(&phone.host, "s")
                .await
                .expect("not asked"),
            "nothing older"
        );
        let Some(EntriesEvent::Entries(_, older)) = seen.lock().last().cloned() else {
            panic!("entries");
        };
        let texts: Vec<String> = older
            .entries
            .iter()
            .map(|kind| format!("{kind:?}"))
            .collect();
        assert!(texts[0].contains("\"E0\""), "{}", texts[0]);
        assert!(texts[59].contains("\"E59\""), "{}", texts[59]);
    });
}

#[test]
fn a_phone_reading_a_session_again_gets_its_entries_at_once() {
    // Measured with the speed probe: a phone that closed the readable view
    // and opened it again waited ~480 ms, for the host's entries tick.
    use kriyon_remote::device_view::EntriesEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        *world.fake.entries.lock() = Ok(vec![note("k0", "E0")]);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        let came: Arc<Mutex<Option<Instant>>> = Arc::default();
        let read = |came: &Arc<Mutex<Option<Instant>>>| -> kriyon_remote_link::device_runtime::EntriesSink {
            let into = Arc::clone(came);
            Arc::new(move |event| {
                if matches!(event, EntriesEvent::Entries(..)) {
                    into.lock().get_or_insert_with(Instant::now);
                }
            })
        };
        phone.view("s", false, Some(read(&came))).await;
        wait_until("the first entries", || came.lock().is_some()).await;
        phone.close("s").await;
        *came.lock() = None;
        let asked_at = Instant::now();
        phone.view("s", false, Some(read(&came))).await;
        wait_until("the entries again", || came.lock().is_some()).await;
        let took = came.lock().expect("came") - asked_at;
        assert!(
            took < Duration::from_millis(150),
            "the entries took {took:?}"
        );
    });
}

#[test]
fn a_session_gone_says_so_in_the_readable_view_with_the_screen_off() {
    use kriyon_remote::device_view::EntriesEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        let seen: Arc<Mutex<Vec<EntriesEvent>>> = Arc::default();
        let into = Arc::clone(&seen);
        phone
            .view(
                "gone",
                false,
                Some(Arc::new(move |event| into.lock().push(event))),
            )
            .await;
        wait_until("the refusal", || {
            seen.lock()
                .iter()
                .any(|event| matches!(event, EntriesEvent::Refused(_)))
        })
        .await;
    });
}

#[test]
fn a_phone_reads_a_session_as_entries_across_a_dropped_link() {
    use kriyon_remote::device_view::EntriesEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        watching(&world, &phone, b"x").await;
        let seen: Arc<Mutex<Vec<EntriesEvent>>> = Arc::default();
        let into = Arc::clone(&seen);
        phone
            .view(
                "s",
                true,
                Some(Arc::new(move |event| into.lock().push(event))),
            )
            .await;
        let texts = |seen: &Mutex<Vec<EntriesEvent>>| -> Vec<String> {
            match seen.lock().last() {
                Some(EntriesEvent::Entries(entries, _)) => entries
                    .iter()
                    .map(|entry| format!("{:?}", entry.kind))
                    .collect(),
                _ => Vec::new(),
            }
        };
        wait_until("the first entry", || texts(&seen).len() == 1).await;
        *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B")]);
        wait_until("the second", || texts(&seen).len() == 2).await;

        // The link drops; meanwhile a third entry is made. Back, the phone
        // asks from what it has and keeps the two.
        world.host.reconnect(&phone.me);
        wait_until("the drop", || phone.state() != Some(LinkState::Connected)).await;
        *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("b", "B"), note("c", "C")]);
        phone.rt.wake();
        phone.until_state(LinkState::Connected).await;
        let id = asked(&world).await;
        answer(&world, id, b"y");
        wait_until("the third", || texts(&seen).len() == 3).await;

        // Back to the terminal: the host stops building for this phone.
        phone.view("s", true, None).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let builds = world.fake.builds.load(Ordering::Relaxed);
        *world.fake.entries.lock() = Ok(vec![note("a", "A"), note("d", "D")]);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(world.fake.builds.load(Ordering::Relaxed), builds);
    });
}

#[test]
fn a_phone_reading_entries_writes_to_claude_without_a_screen() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        phone.view("s", false, None).await;
        // The host names the run on this screen-off stream; until then
        // there is nothing to name.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match phone
                .rt
                .compose(&phone.host, "s", "run the tests".into())
                .await
            {
                Ok(()) => break,
                Err(DeviceError::NoScreen) => {}
                Err(other) => panic!("{other:?}"),
            }
            assert!(Instant::now() < deadline, "never told the run");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Typed as the desktop's composer types it, then Enter.
        wait_until("the message typed", || {
            world.fake.typed.lock().ends_with(b"\r")
        })
        .await;
        let typed = String::from_utf8(world.fake.typed.lock().clone()).expect("utf8");
        assert!(typed.contains("run the tests"), "{typed:?}");
        assert!(world.asks.lock().is_empty(), "no screen asked for");
    });
}

/// `text` composed on `phone`, once it knows the session's run.
async fn compose_when_ready(phone: &Phone, text: &str) -> Result<(), DeviceError> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match phone.rt.compose(&phone.host, "s", text.into()).await {
            Err(DeviceError::NoScreen) => {}
            other => return other,
        }
        assert!(Instant::now() < deadline, "never told the run");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn a_message_waits_while_someone_is_typing_in_claude_at_the_computer() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
        phone.view("s", false, Some(Arc::new(|_| {}))).await;
        world.fake.gate.lock().set_input_box(true);
        assert_eq!(
            compose_when_ready(&phone, "hi").await,
            Err(DeviceError::Link(
                kriyon_remote::device_view::refusal_words(RefuseReason::InputBoxInUse).into()
            ))
        );
        assert!(world.fake.typed.lock().is_empty(), "nothing typed");
        // Theirs sent or cleared: the message goes.
        world.fake.gate.lock().set_input_box(false);
        assert_eq!(compose_when_ready(&phone, "hi").await, Ok(()));
        assert!(!world.fake.typed.lock().is_empty());
    });
}

#[test]
fn a_message_typed_into_an_empty_box_goes_in_whole_though_it_fills_the_box() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        world
            .fake
            .fills_input_box
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
        phone.view("s", false, Some(Arc::new(|_| {}))).await;
        assert_eq!(compose_when_ready(&phone, "hi").await, Ok(()));
        let typed = String::from_utf8(world.fake.typed.lock().clone()).expect("text");
        assert!(typed.contains("hi"), "{typed:?}");
        assert!(typed.ends_with('\r'), "and its Enter: {typed:?}");
    });
}

#[test]
fn a_compose_refused_while_a_dialog_shows_leaves_the_entries_showing() {
    use kriyon_remote::device_view::EntriesEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        let seen: Arc<Mutex<Vec<EntriesEvent>>> = Arc::default();
        let into = Arc::clone(&seen);
        phone
            .view(
                "s",
                false,
                Some(Arc::new(move |event| into.lock().push(event))),
            )
            .await;
        wait_until("the entries", || !seen.lock().is_empty()).await;
        world
            .fake
            .gate
            .lock()
            .set_dialog(kriyon_remote::authorize::Dialog {
                showing: true,
                changed_at_seq: None,
            });
        // Refused, and the phone is told why.
        let deadline = Instant::now() + Duration::from_secs(10);
        let refused = loop {
            match phone.rt.compose(&phone.host, "s", "hi".into()).await {
                Err(DeviceError::NoScreen) => {}
                other => break other,
            }
            assert!(Instant::now() < deadline, "never told the run");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(
            refused,
            Err(DeviceError::Link(
                kriyon_remote::device_view::refusal_words(RefuseReason::DialogOpen).into()
            ))
        );
        assert!(world.fake.typed.lock().is_empty(), "nothing typed");
        assert!(
            !seen
                .lock()
                .iter()
                .any(|event| matches!(event, EntriesEvent::Refused(_))),
            "the entries still show"
        );
    });
}

#[test]
fn a_phone_gives_back_control_and_turns_its_alerts_off_and_on() {
    run(async {
        let world = world().await;
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        // It types, so it typed last; then gives back: the host holds it.
        watching(&world, &phone, b"screen").await;
        phone
            .rt
            .input(&phone.host, "s", b"a".to_vec())
            .await
            .expect("types");
        phone.typed_ack().await;
        wait_until("it typed last", || phone.holds_control()).await;
        phone
            .rt
            .give_back(&phone.host, "s")
            .await
            .expect("gives back");
        wait_until("the host holds it", || {
            phone.seen.last().is_some_and(|(_, view)| {
                view.control
                    .get("s")
                    .is_some_and(|control| control.holder == Holder::Host)
            })
        })
        .await;

        phone
            .rt
            .send_push_token(&phone.host, 4, b"sealed".to_vec())
            .await
            .expect("sent");
        wait_until("the token kept", || {
            !world.fake.push_tokens.lock().is_empty()
        })
        .await;
        phone.rt.forget_push_token(&phone.host).await.expect("sent");
        wait_until("the token gone", || {
            world.fake.push_tokens.lock().is_empty()
        })
        .await;
    });
}

#[test]
fn a_host_asleep_past_the_heartbeat_shows_lost_then_recovers() {
    run(async {
        let world = world().await;
        let beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        watching(&world, &phone, b"awake").await;

        // The host sleeps: no heartbeat, but the socket is still there.
        beats.sleep();
        phone.until_state(LinkState::Lost).await;
        // When it was last heard from shows while it is lost.
        let lost = phone.seen.facts().expect("told");
        assert!(lost.last_seen_ms.is_some_and(|at| at > 0), "{lost:?}");
        assert!(
            phone
                .rt
                .input(&phone.host, "s", b"x".to_vec())
                .await
                .is_err(),
            "typing is off while lost"
        );

        // It wakes: the device dials again and redraws.
        beats.wake();
        phone.rt.wake();
        phone.until_state(LinkState::Connected).await;
        let id = asked(&world).await;
        answer(&world, id, b"woke");
        phone.until_screen(b"woke").await;
        assert!(!phone.holds_control(), "control is asked for again");
        assert_eq!(world.fake.typed.lock().as_slice(), b"", "nothing replayed");
    });
}

#[test]
fn a_host_that_crashed_mid_write_comes_back_with_nothing_replayed() {
    run(async {
        let world = world().await;
        // The restarted host listens where this one does: where the device dials.
        let port = world
            .host
            .addr()
            .ip_addrs()
            .copied()
            .find(std::net::SocketAddr::is_ipv4)
            .expect("a loopback address");
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        watching(&world, &phone, b"before").await;

        // Typing, and the host goes down as it arrives.
        let _ = phone.rt.input(&phone.host, "s", b"mid".to_vec()).await;
        world.host.close().await;
        wait_until("the crash", || phone.state() != Some(LinkState::Connected)).await;
        drop(world);

        // The app starts again; the session lived on in its daemon.
        let world = world_on(port).await;
        let _beats = Beats::start(&world);
        world.fake.paired.lock().insert(phone.me, Role::Controller);
        phone.rt.wake();
        phone.until_state(LinkState::Connected).await;
        let id = asked(&world).await;
        answer(&world, id, b"after");
        phone.until_screen(b"after").await;
        assert!(!phone.holds_control(), "a new app start gives no control");

        // Typing again needs control again, and only the new typing lands.
        phone
            .rt
            .input(&phone.host, "s", b"new".to_vec())
            .await
            .expect("types");
        wait_until("the new typing", || !world.fake.typed.lock().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            world.fake.typed.lock().as_slice(),
            b"new",
            "nothing replayed"
        );
    });
}

#[test]
fn a_device_removed_while_watching_shows_removed_and_stops() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        watching(&world, &phone, b"screen").await;

        world.fake.paired.lock().remove(&phone.me);
        world.host.cut_off(&phone.me);
        phone.until_state(LinkState::Removed).await;
        assert!(phone
            .rt
            .input(&phone.host, "s", b"x".to_vec())
            .await
            .is_err());
        // It doesn't come back.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(phone.state(), Some(LinkState::Removed));
        assert_eq!(world.fake.typed.lock().as_slice(), b"");
    });
}

#[test]
fn a_device_that_never_reads_its_control_stream_is_closed_too_slow() {
    run(async {
        let world = world().await;
        // Says hello, then never reads again.
        let (_stuck, stuck_link, _stuck_writer, _stuck_reader) =
            device(&world, 3, Role::Viewer).await;
        let (_ok, _ok_link, _ok_writer, mut ok_reader) = device(&world, 4, Role::Viewer).await;
        // The other device keeps reading: the last heartbeat and the last
        // change it heard.
        let heard = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let changed = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let hearing = Arc::clone(&heard);
        let seeing = Arc::clone(&changed);
        tokio::spawn(async move {
            while let Ok(Some(Decoded::Message(message))) = ok_reader.next().await {
                match message {
                    ToDevice::Heartbeat { at, .. } => hearing.store(at, Ordering::Relaxed),
                    ToDevice::SessionStatus { session } => {
                        if let Ok(at) = session.title.trim().parse() {
                            seeing.store(at, Ordering::Relaxed);
                        }
                    }
                    _ => {}
                }
            }
        });

        // Session changes pile up behind the stuck device until its queue
        // is full: a few KiB each, as a long title makes them. Each batch
        // waits for the reading device to hear the last: faster, and a
        // pause of a few ms in its reader (seen on Windows) overflows its
        // queue too, which is right, but not what this tests.
        let deadline = Instant::now() + PATIENCE;
        let mut at = 0;
        let code = loop {
            for _ in 0..20 {
                at += 1;
                *world.fake.title.lock() = format!("{at:>4000}");
                world.serve.sessions_changed();
            }
            if let Ok(code) =
                tokio::time::timeout(Duration::from_millis(1), stuck_link.closed()).await
            {
                break code;
            }
            while changed.load(Ordering::Relaxed) != at && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert!(
                Instant::now() < deadline,
                "the stuck device was never closed"
            );
        };
        assert_eq!(code, Some(CloseCode::TooSlow));

        // The host is unaffected: the other device still hears it.
        world.serve.heartbeat(at + 1);
        wait_until("the other device's heartbeat", || {
            heard.load(Ordering::Relaxed) == at + 1
        })
        .await;
    });
}

#[test]
fn an_unknown_message_is_refused_and_the_link_goes_on() {
    run(async {
        let world = world().await;
        let (_phone, _link, mut writer, mut reader) = device(&world, 3, Role::Viewer).await;
        // Length 2: tag 120 (one varint byte), then a body byte.
        writer
            .send_encoded(&[0, 0, 0, 2, 120, 7])
            .await
            .expect("sent");
        assert_eq!(
            next(&mut reader).await,
            ToDevice::Refused {
                reason: RefuseReason::UnknownMessage
            }
        );
        world.serve.heartbeat(42);
        assert!(matches!(
            next(&mut reader).await,
            ToDevice::Heartbeat { at: 42, .. }
        ));
    });
}

#[test]
fn an_oversize_length_ends_that_stream_and_nothing_else() {
    run(async {
        let world = world().await;
        let (_phone, link, _cw, mut control) = device(&world, 3, Role::Viewer).await;
        let (mut writer, mut reader) = link.open_stream().await.expect("stream");
        // Claims 4 GiB: refused from the header, never buffered.
        writer
            .send_encoded(&[0xFF, 0xFF, 0xFF, 0xFF, 0])
            .await
            .expect("sent");
        let ended = tokio::time::timeout(PATIENCE, reader.next())
            .await
            .expect("the stream ends");
        assert!(!matches!(ended, Ok(Some(Decoded::Message(_)))), "{ended:?}");
        // The link and its control stream are fine.
        world.serve.heartbeat(7);
        assert!(matches!(
            next(&mut control).await,
            ToDevice::Heartbeat { at: 7, .. }
        ));
        let (mut again, mut screen) = link.open_stream().await.expect("another stream");
        again
            .send(&FromDevice::Open {
                session_id: "s".into(),
                screen: true,
            })
            .await
            .expect("open");
        let id = asked(&world).await;
        answer(&world, id, b"fine");
        assert!(matches!(next(&mut screen).await, ToDevice::Snapshot { .. }));
    });
}

#[test]
fn a_session_opened_while_reconnecting_is_drawn_once_back() {
    run(async {
        let world = world().await;
        let beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        beats.sleep();
        phone.until_state(LinkState::Lost).await;
        phone.open().await;
        beats.wake();
        phone.rt.wake();
        phone.until_state(LinkState::Connected).await;
        let id = asked(&world).await;
        answer(&world, id, b"late");
        phone.until_screen(b"late").await;
    });
}

// Remote starts: a device starts a session, sees it, and a resend across a
// reconnect still makes one.

/// A world whose project "p" may be started in, a start making session "s".
async fn startable() -> World {
    let world = world().await;
    world.fake.folders.lock().insert(
        "p".into(),
        kriyon_remote::authorize::ProjectFolder::Approved,
    );
    *world.fake.start_result.lock() = Ok("s".into());
    world
}

impl Phone {
    async fn until_projects(&self) {
        wait_until("the project list", || {
            self.seen
                .last()
                .is_some_and(|(_, view)| view.projects.iter().any(|project| project.id == "p"))
        })
        .await;
    }
}

#[test]
fn a_controller_starts_a_session_then_sees_its_screen() {
    run(async {
        let world = startable().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        phone.until_projects().await;
        let started = phone
            .rt
            .start_session(&phone.host, "p", Some("Fix login".into()))
            .await;
        assert_eq!(started, Ok("s".to_string()));
        let asked_for = world.fake.starts.lock().clone();
        assert_eq!(asked_for.len(), 1);
        assert_eq!(asked_for[0].1.title.as_deref(), Some("Fix login"));
        watching(&world, &phone, b"the new session").await;
    });
}

#[test]
fn a_start_resent_across_a_reconnect_makes_one_session() {
    run(async {
        let world = startable().await;
        let _beats = Beats::start(&world);
        *world.fake.start_delay.lock() = Duration::from_millis(800);
        let phone = Arc::new(Phone::connect(&world, 3, Role::Controller).await);
        phone.until_projects().await;
        let starting = {
            let phone = Arc::clone(&phone);
            tokio::spawn(async move { phone.rt.start_session(&phone.host, "p", None).await })
        };
        wait_until("the start reaching the host", || {
            !world.fake.starts.lock().is_empty()
        })
        .await;
        // The link drops before the answer comes.
        world.host.reconnect(&phone.me);
        wait_until("the drop", || phone.state() != Some(LinkState::Connected)).await;
        phone.rt.wake();
        let started = tokio::time::timeout(PATIENCE, starting)
            .await
            .expect("answered after the reconnect")
            .expect("task");
        assert_eq!(started, Ok("s".to_string()));
        assert_eq!(world.fake.starts.lock().len(), 1, "one session, not two");
    });
}

/// A Controller removed while its start is under way (its project being
/// looked up): the start is checked again before the shell opens, and
/// refused.
#[test]
fn a_controller_removed_during_its_start_starts_nothing() {
    run(async {
        let world = startable().await;
        let _beats = Beats::start(&world);
        *world.fake.folder_delay.lock() = Duration::from_millis(500);
        let phone = Arc::new(Phone::connect(&world, 3, Role::Controller).await);
        phone.until_projects().await;
        let starting = {
            let phone = Arc::clone(&phone);
            tokio::spawn(async move { phone.rt.start_session(&phone.host, "p", None).await })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        world.fake.paired.lock().remove(&phone.me);
        let refused = tokio::time::timeout(PATIENCE, starting)
            .await
            .expect("answered")
            .expect("task");
        assert_eq!(refused, Err(StartError::Refused(RefuseReason::NotPaired)));
        assert!(world.fake.starts.lock().is_empty(), "nothing started");
    });
}

/// A start whose device went away before its shell was asked for is
/// dropped: nobody is there to use it.
#[test]
fn a_start_whose_link_closed_before_it_ran_starts_nothing() {
    run(async {
        let world = startable().await;
        let _beats = Beats::start(&world);
        *world.fake.folder_delay.lock() = Duration::from_millis(500);
        let phone = Arc::new(Phone::connect(&world, 3, Role::Controller).await);
        phone.until_projects().await;
        let starting = {
            let phone = Arc::clone(&phone);
            tokio::spawn(async move { phone.rt.start_session(&phone.host, "p", None).await })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        // The phone stops: its link closes while the project is looked up.
        phone.rt.disconnect(&phone.host).await;
        starting.abort();
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(world.fake.starts.lock().is_empty(), "nothing started");
    });
}

#[test]
fn a_viewer_cant_start_and_is_told_why_in_words() {
    run(async {
        let world = startable().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        phone.until_projects().await;
        let refused = phone.rt.start_session(&phone.host, "p", None).await;
        assert_eq!(refused, Err(StartError::Refused(RefuseReason::NotAllowed)));
        assert_eq!(
            refused.expect_err("refused").words(),
            "This device isn't allowed to do that."
        );
        assert!(world.fake.starts.lock().is_empty());
    });
}

// One view per session: the last asked is what the host sees, whatever
// order the asks arrive in, and a link going down never fails one.

#[test]
fn a_view_asked_as_the_link_comes_back_opens_one_stream() {
    run(async {
        let world = world().await;
        let beats = Beats::start(&world);
        let phone = Arc::new(Phone::connect(&world, 3, Role::Viewer).await);
        beats.sleep();
        phone.until_state(LinkState::Lost).await;
        // Open while the link is down: the link coming back opens it.
        phone.open().await;
        beats.wake();
        phone.rt.wake();
        // As at a cold start: the app asks again while that open is under
        // way, on and on until the link is up and a while after.
        // The same view asked again (its screen kept, not a new one).
        let asking = Arc::clone(&phone);
        let again = tokio::spawn(async move {
            for _ in 0..200 {
                asking.keep_screen("s", None).await;
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        phone.until_state(LinkState::Connected).await;
        again.await.expect("asks");
        let id = asked(&world).await;
        answer(&world, id, b"once");
        phone.until_screen(b"once").await;
        // The host refuses a second stream of a session a device has open.
        let refused = phone
            .screen
            .lock()
            .iter()
            .any(|event| matches!(event, ScreenEvent::Refused(_)));
        assert!(!refused, "a second stream was opened, and refused");
    });
}

#[test]
fn a_view_older_than_one_taken_changes_nothing() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        // Asked second but arriving first: the open, numbered 2, stands.
        phone
            .rt
            .set_view(
                &phone.host,
                "s",
                2,
                SessionView::Open {
                    screen: ScreenView::Off,
                    entries: None,
                },
            )
            .await
            .expect("opens");
        wait_until("onlooked", || world.fake.onlooked.lock().contains("s")).await;
        phone
            .rt
            .set_view(&phone.host, "s", 1, SessionView::Closed)
            .await
            .expect("taken, and ignored");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            world.fake.onlooked.lock().contains("s"),
            "a stale close closed it"
        );
        // A newer close does.
        phone.seq.store(3, Ordering::Relaxed);
        phone.close("s").await;
        wait_until("closed", || !world.fake.onlooked.lock().contains("s")).await;
    });
}

#[test]
fn views_changed_while_the_link_drops_never_fail_and_show_once_back() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        watching(&world, &phone, b"before").await;
        world.host.reconnect(&phone.me);
        // Each is taken (Phone::ask expects it), whatever the link is doing.
        phone.view("s", false, None).await;
        phone.view("s", true, None).await;
        phone.until_state(LinkState::Connected).await;
        let id = asked(&world).await;
        answer(&world, id, b"after");
        phone.until_screen(b"after").await;
    });
}

#[test]
fn a_screen_asked_for_again_starts_from_a_fresh_snapshot() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        watching(&world, &phone, b"first").await;
        // The page loaded again: it asks for the whole screen.
        phone.open().await;
        let id = asked(&world).await;
        answer(&world, id, b"again");
        phone.until_screen(b"again").await;
    });
}

#[test]
fn a_screen_turned_off_and_on_at_once_still_starts_fresh() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        watching(&world, &phone, b"first").await;
        // A terminal unmounted and mounted again, faster than the stream.
        tokio::join!(phone.view("s", false, None), phone.open());
        let id = asked(&world).await;
        answer(&world, id, b"remounted");
        phone.until_screen(b"remounted").await;
    });
}

#[test]
fn entries_turned_on_with_the_screen_kept_ask_for_no_new_screen() {
    use kriyon_remote::device_view::EntriesEvent;
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
        let phone = Phone::connect(&world, 3, Role::Viewer).await;
        watching(&world, &phone, b"x").await;
        let seen: Arc<Mutex<Vec<EntriesEvent>>> = Arc::default();
        let into = Arc::clone(&seen);
        phone
            .keep_screen("s", Some(Arc::new(move |event| into.lock().push(event))))
            .await;
        wait_until("the entries", || !seen.lock().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(world.asks.lock().is_empty(), "a new screen was asked for");
    });
}

/// A phone reading a session opens its terminal while Claude asks, and says
/// its size as the terminal opens: the screen comes and nothing is refused.
/// Seen on the emulator against the Windows PC: a blank terminal and "This
/// device isn't allowed to do that." twice.
#[test]
fn opening_the_terminal_while_claude_asks_draws_it_and_refuses_nothing() {
    run(async {
        let world = world().await;
        let _beats = Beats::start(&world);
        *world.fake.entries.lock() = Ok(vec![note("a", "A")]);
        world
            .fake
            .gate
            .lock()
            .set_dialog(kriyon_remote::authorize::Dialog {
                showing: true,
                changed_at_seq: Some(0),
            });
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        phone.view("s", false, Some(Arc::new(|_| {}))).await;
        // Its run named on the screen-off stream, as the readable view has it.
        tokio::time::sleep(Duration::from_millis(300)).await;
        // The terminal opens: the screen on, then the phone's size at once.
        phone.view("s", true, Some(Arc::new(|_| {}))).await;
        let _ = phone.rt.resize(&phone.host, "s", 80, 30).await;
        let id = asked(&world).await;
        answer(&world, id, b"asking");
        phone.until_screen(b"asking").await;
        let _ = phone.rt.resize(&phone.host, "s", 80, 30).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let refused: Vec<_> = phone
            .screen
            .lock()
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    ScreenEvent::Refused(_) | ScreenEvent::WriteRefused { .. }
                )
            })
            .cloned()
            .collect();
        assert!(refused.is_empty(), "{refused:?}");
    });
}

/// A device dials the host where it said it is now, not only where its
/// pairing code said: the host tells it on every link (ADR-0065).
#[test]
fn a_device_dials_where_the_host_last_said_it_is() {
    run(async {
        let world = world().await;
        world.serve.set_reachable(
            vec!["192.0.2.7:49731".into()],
            Some("https://relay.example.test/".into()),
        );
        let phone = Phone::connect(&world, 3, Role::Controller).await;
        wait_until("the host's addresses kept", || {
            phone.seen.last().is_some_and(|(_, view)| {
                view.reachable
                    .as_ref()
                    .is_some_and(|reachable| reachable.addrs == ["192.0.2.7:49731"])
            })
        })
        .await;
        let dial = phone.rt.dial_addr(&phone.host).await.expect("a host");
        let ips: Vec<String> = dial.ip_addrs().map(ToString::to_string).collect();
        assert_eq!(ips, ["192.0.2.7:49731"]);
        let relays: Vec<String> = dial.relay_urls().map(ToString::to_string).collect();
        assert_eq!(relays, ["https://relay.example.test/"]);
    });
}
