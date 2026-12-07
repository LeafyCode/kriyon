//! A development host for the phone app: the app's own remote-access code
//! (pairing, accepting, serving streams) over one live fake session, so the
//! phone app in the Simulator can pair, watch and type without the desktop
//! app. It lists more sessions than that one, one of each kind a phone's
//! Home shows (asking, your turn, running, idle), and three projects for a
//! new session. `KRIYON_DEV_HOST_NAME` names it (say, a second one that goes
//! away). Never part of the app.
//!
//! ```sh
//! cargo run -p kriyon --example dev_host -- [invite-file]
//! ```
//!
//! It prints the pairing code (the QR code's text) and writes it to
//! `invite-file` if given. Paste it into the phone; then type the six digits
//! the phone shows here, one line; `ask` or `answer` puts the live
//! session's question up or answers it. The session prints a line every two
//! seconds; what the phone types is echoed into it. Its readable view is a
//! short made-up conversation that grows from when it is opened, ending on a
//! question. With `KRIYON_DEV_HOST_BIG=1` the session is a long one, for the
//! speed probe (`kriyon-remote-link`'s `speed_probe` example): 500 earlier
//! entries to page back through, and 4 MB of earlier output, as much as a
//! real session's daemon keeps. `KRIYON_DEV_SECRET`, `KRIYON_RELAY_URL` and
//! `KRIYON_RELAY_PASS` (as `kriyon-relay-client`'s `relay_pass` example
//! prints them) put it on our relay with a registered device key.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::BufRead as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kriyon_core::daemon::DaemonEvent;
use kriyon_core::readable::{EntryKind, Keyed, StepState};
use kriyon_core::session::SessionStatus;
use kriyon_core::standing::StandingState;
use kriyon_core::work_report::ReportOutcome;
use kriyon_remote::authorize::{Dialog, PendingWrite, ProjectFolder};
use kriyon_remote::control::Change;
use kriyon_remote::message::{
    Diff, EndpointId, PlanUsage, ProjectInfo, Question, RefuseReason, Role, SessionInfo,
    UsageWindow,
};
use kriyon_remote::writer::SessionGate;
use kriyon_remote_link::host::{Host, PairedDevices};
use kriyon_remote_link::host_runtime::{CodeOutcome, HostSetup, RemoteRuntime};
use kriyon_remote_link::host_runtime::{
    DaemonAsk, EntriesBuilt, LiveSession, RemoteStart, Serve, ServeHost,
};
use kriyon_remote_link::{LinkConfig, RelayAccess};
use parking_lot::Mutex;

/// This dev host's name: `KRIYON_DEV_HOST_NAME`, so a second one can be
/// told apart (say, as the one that goes away), else "Dev host".
fn dev_host_name() -> String {
    std::env::var("KRIYON_DEV_HOST_NAME").unwrap_or_else(|_| "Dev host".into())
}

/// The one session's id.
const SESSION: &str = "dev";
/// Its screen size.
const SIZE: (u16, u16) = (80, 24);
/// Lines the screen keeps for a snapshot.
const SCREEN_LINES: usize = 20;

/// The app, faked: paired devices in memory, one session.
struct DevApp {
    paired: Mutex<HashMap<EndpointId, Role>>,
    gate: Mutex<SessionGate>,
    /// The session's last lines, for snapshots.
    lines: Mutex<Vec<String>>,
    serve: Mutex<Option<Serve>>,
    /// When the readable view was first read since nobody read it: its
    /// conversation follows the clock from there.
    reading_since: Mutex<Instant>,
    /// When its entries were last built: a reader looks every second or so.
    last_read: Mutex<Option<Instant>>,
    /// The live session shows its question (typed `ask` / `answer` here).
    asking: std::sync::atomic::AtomicBool,
}

impl DevApp {
    /// The live session's question shows (`true`) or was answered: on its
    /// screen (the gate, which writes check) and in its list entry.
    fn set_asking(&self, asking: bool) {
        self.asking
            .store(asking, std::sync::atomic::Ordering::Relaxed);
        self.gate.lock().set_dialog(Dialog {
            showing: asking,
            changed_at_seq: Some(0),
        });
        if let Some(serve) = self.serve.lock().clone() {
            serve.sessions_changed();
        }
        println!(
            "dev host: {}",
            if asking {
                "the question shows"
            } else {
                "the question was answered"
            }
        );
    }

    fn tell(&self, change: Option<Change>) {
        let serve = self.serve.lock().clone();
        if let (Some(serve), Some(change)) = (serve, change) {
            serve.broadcast_control(SESSION, change);
        }
    }

    /// Output from the session: kept for snapshots, sent to watchers.
    fn output(&self, text: &str) {
        {
            let mut lines = self.lines.lock();
            lines.push(text.trim_end().to_string());
            let extra = lines.len().saturating_sub(SCREEN_LINES);
            lines.drain(..extra);
        }
        let serve = self.serve.lock().clone();
        if let Some(serve) = serve {
            let _ = serve.on_event(SESSION, DaemonEvent::Output(text.as_bytes()));
        }
    }

    /// The screen as it is now: cleared, then the kept lines.
    fn snapshot(&self) -> Vec<u8> {
        let mut screen = b"\x1b[2J\x1b[H".to_vec();
        for line in self.lines.lock().iter() {
            screen.extend_from_slice(line.as_bytes());
            screen.extend_from_slice(b"\r\n");
        }
        screen
    }
}

/// Claude's reply in the made-up conversation, which arrives a few words at
/// a time.
const REPLY: &str = "The login form sends the password before the token is ready, so the \
first try always fails. I'll wait for the token, then send.";

/// The made-up conversation at `beat` (one every two seconds): the reply
/// grows in place, a step runs then finishes, a report, then a question
/// answered only in the terminal, where it stays.
/// Whether the session is a long one (`KRIYON_DEV_HOST_BIG=1`).
fn big() -> bool {
    static BIG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BIG.get_or_init(|| std::env::var("KRIYON_DEV_HOST_BIG").is_ok_and(|v| v == "1"))
}

/// A long session's earlier turns, before the made-up conversation.
fn earlier_turns() -> Vec<Keyed> {
    const ASKS: [&str; 6] = [
        "Look at the next failing test and fix it.",
        "Why does the login form send twice?",
        "Add a test for the 429 message.",
        "Can the retry give up sooner?",
        "Run the whole suite and tell me what fails.",
        "Tidy the rate limiter, it's hard to read.",
    ];
    const ANSWERS: [&str; 6] = [
        "The fixture was out of date. I updated it and the suite passes now.",
        "The button sent on both press and submit. It sends once now, with a test.",
        "Added it: the form shows the server's message and keeps the fields.",
        "It gives up after one try now, so a bad password isn't sent twice.",
        "Two tests fail, both in the limiter. Looking at the first one.",
        "Split it into a counter and a clock, each with its own tests.",
    ];
    let mut dice = Dice(0x5851_f42d_4c95_7f2d);
    (0..500)
        .map(|n| Keyed {
            key: format!("early-{n}"),
            kind: if n % 2 == 0 {
                EntryKind::You {
                    text: dice.pick(&ASKS).into(),
                }
            } else {
                EntryKind::Claude {
                    text: dice.pick(&ANSWERS).into(),
                    done: true,
                }
            },
        })
        .collect()
}

/// A small seeded random source, so the sample output is the same each run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    /// One of `items`.
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        let at = usize::try_from(self.roll()).unwrap_or(0) % items.len();
        items[at]
    }
}

const FILES: [&str; 12] = [
    "src/auth/login.ts",
    "src/auth/token.ts",
    "src/auth/session.ts",
    "src/api/client.ts",
    "src/api/retry.ts",
    "src/routes/login.tsx",
    "src/routes/signup.tsx",
    "src/components/Form.tsx",
    "src/lib/rateLimit.ts",
    "src/lib/clock.ts",
    "server/handlers/login.rs",
    "server/middleware/limit.rs",
];
const TESTS: [&str; 8] = [
    "waits for the token before sending",
    "retries once on a 401",
    "keeps the form's fields after a failed send",
    "limits five tries a minute per address",
    "clears the session on sign out",
    "refreshes a token that is about to expire",
    "shows the server's message on a 429",
    "never logs the password",
];
const SAYINGS: [&str; 6] = [
    "The form sent before the token was ready. It waits for it now.",
    "That test read the real clock, so it was flaky; it uses a fake one now.",
    "The limiter counted per session, not per address. Fixed, with a test.",
    "Running the suite again to check nothing else broke.",
    "All green. Looking at the next failing test.",
    "The retry gives up after one try, so a bad password isn't sent twice.",
];

/// One step of a Claude Code session, as its terminal shows it: a tool
/// call and its result, a test run, or a short reply. Colours as Claude
/// Code's: a dot before each step, dim results under a corner.
fn claude_step(dice: &mut Dice) -> String {
    const DOT: &str = "\x1b[38;5;250m⏺\x1b[0m";
    const DIM: &str = "\x1b[2m";
    const OFF: &str = "\x1b[0m";
    const GREEN: &str = "\x1b[32m";
    const RED: &str = "\x1b[31m";
    let file = dice.pick(&FILES);
    match dice.roll() % 5 {
        0 => format!(
            "{DOT} \x1b[1mRead\x1b[0m({file})\r\n  {DIM}⎿  Read {} lines{OFF}\r\n\r\n",
            40 + dice.roll() % 400
        ),
        1 => {
            let added = 1 + dice.roll() % 12;
            let removed = dice.roll() % 6;
            let plural =
                |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
            let added = plural(added, "addition", "additions");
            let removed = plural(removed, "removal", "removals");
            format!(
                "{DOT} \x1b[1mUpdate\x1b[0m({file})\r\n  {DIM}⎿  Updated {file} with {added} and {removed}{OFF}\r\n\r\n"
            )
        }
        2 => {
            let mut out = format!(
                "{DOT} \x1b[1mBash\x1b[0m(pnpm test {})\r\n",
                file.rsplit('/')
                    .next()
                    .unwrap_or(file)
                    .split('.')
                    .next()
                    .unwrap_or("")
            );
            let total = 3 + dice.roll() % 5;
            let mut failed = 0;
            for _ in 0..total {
                let name = dice.pick(&TESTS);
                let ms = 2 + dice.roll() % 300;
                if dice.roll().is_multiple_of(7) {
                    failed += 1;
                    let _ = write!(out, "  {DIM}⎿{OFF}  {RED}✗{OFF} {name} ({ms} ms)\r\n");
                } else {
                    let _ = write!(out, "  {DIM}⎿{OFF}  {GREEN}✓{OFF} {name} ({ms} ms)\r\n");
                }
            }
            let passed = total - failed;
            let _ = write!(
                out,
                "     {DIM}Tests: {failed} failed, {passed} passed, {total} total · {}.{} s{OFF}\r\n\r\n",
                dice.roll() % 4,
                dice.roll() % 10
            );
            out
        }
        3 => {
            let found = 1 + dice.roll() % 9;
            let files = if found == 1 { "file" } else { "files" };
            format!(
                "{DOT} \x1b[1mSearch\x1b[0m(pattern: \"{}\", path: \"src\")\r\n  {DIM}⎿  Found {found} {files}{OFF}\r\n\r\n",
                dice.pick(&["token", "retry", "rateLimit", "session", "401"])
            )
        }
        _ => format!("{DOT} {}\r\n\r\n", dice.pick(&SAYINGS)),
    }
}

/// The session's earlier output: a few hundred lines, or with [`big`]
/// about 4 MB of them, as much as a real session's daemon keeps. It reads
/// like a Claude Code session, with files, tests and numbers varying from
/// step to step, so it packs about as well as real terminal output does.
fn earlier_output() -> Vec<u8> {
    let size = if big() { 4 << 20 } else { 16 << 10 };
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut out = Vec::with_capacity(size + 1024);
    while out.len() < size {
        out.extend_from_slice(claude_step(&mut dice).as_bytes());
    }
    out
}

fn conversation(beat: u64, asking: bool) -> Vec<Keyed> {
    let keyed = |key: &str, kind: EntryKind| Keyed {
        key: key.into(),
        kind,
    };
    let mut entries = if big() { earlier_turns() } else { Vec::new() };
    entries.push(keyed(
        "you",
        EntryKind::You {
            text: "Fix the login bug on the sign-in page".into(),
        },
    ));
    let words: Vec<&str> = REPLY.split(' ').collect();
    let shown = usize::try_from(beat * 4)
        .unwrap_or(usize::MAX)
        .min(words.len());
    entries.push(keyed(
        "claude",
        EntryKind::Claude {
            text: words[..shown.max(1)].join(" "),
            done: shown == words.len(),
        },
    ));
    if beat >= 3 {
        entries.push(keyed(
            "read",
            EntryKind::Step {
                name: "Read".into(),
                target: "src/login.ts".into(),
                state: if beat >= 5 {
                    StepState::Done
                } else {
                    StepState::Running
                },
            },
        ));
    }
    if beat >= 6 {
        entries.push(keyed(
            "test",
            EntryKind::Step {
                name: "Bash".into(),
                target: "npm test".into(),
                state: if beat >= 8 {
                    StepState::Failed
                } else {
                    StepState::Running
                },
            },
        ));
    }
    if beat >= 8 {
        entries.push(keyed(
            "report",
            EntryKind::Report {
                summary: "Waited for the token before sending; one test still fails.".into(),
                outcome: ReportOutcome::Completed,
                event: String::new(),
            },
        ));
    }
    if beat >= 9 {
        entries.push(keyed(
            "note",
            EntryKind::Note {
                text: "Context compacted".into(),
            },
        ));
    }
    // The question shows only while it is asked, as a real host's does.
    if beat >= 10 && asking {
        entries.push(keyed(
            "asking",
            EntryKind::Asking {
                header: "Tests".into(),
                question: "Fix the failing test too?".into(),
                options: vec!["Yes, fix it".into(), "No, leave it".into()],
            },
        ));
    }
    entries
}

impl PairedDevices for DevApp {
    fn role(&self, device: &EndpointId) -> Option<Role> {
        self.paired.lock().get(device).copied()
    }
}

/// The time now, in Unix milliseconds.
fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis()),
    )
    .unwrap_or(0)
}

impl ServeHost for DevApp {
    fn host_name(&self) -> String {
        dev_host_name()
    }

    fn sessions(&self) -> Vec<SessionInfo> {
        // One of each kind a phone's Home shows; only `SESSION` is live.
        let now = now_ms();
        let minutes_ago = |minutes: i64| now - minutes * 60_000;
        let listed = |id: &str, title: &str, project: &str, standing: StandingState, ago: i64| {
            let needs_you = standing == StandingState::AwaitingInput;
            SessionInfo {
                id: id.into(),
                title: title.into(),
                project_id: project.into(),
                status: match standing {
                    StandingState::Running => SessionStatus::Running,
                    StandingState::AwaitingInput => SessionStatus::Waiting,
                    _ => SessionStatus::Idle,
                },
                standing,
                needs_you,
                dialog_open: false,
                last_change_ms: minutes_ago(ago),
                question: None,
                activity: None,
                running_since_ms: None,
                turn_summary: None,
                question_asked_at: None,
                diff: None,
            }
        };
        // Every part of a Home card has something to show: the question and
        // its options, a finished turn's summary and diff, a running tool
        // and its clock.
        let running = |id: &str, title: &str, project: &str, ago: i64, tool: &str| SessionInfo {
            activity: Some(tool.into()),
            running_since_ms: Some(minutes_ago(ago)),
            ..listed(id, title, project, StandingState::Running, ago)
        };
        vec![
            SessionInfo {
                dialog_open: self.asking.load(std::sync::atomic::Ordering::Relaxed),
                question: self.asking.load(std::sync::atomic::Ordering::Relaxed).then(|| Question {
                    text: "The form sends before the token is ready. Wait for the token, or retry once on a 401?".into(),
                    options: vec![
                        "Wait for the token".into(),
                        "Retry once on a 401".into(),
                        "Both".into(),
                    ],
                }),
                ..listed(
                    SESSION,
                    "Fix the login bug",
                    "api",
                    StandingState::AwaitingInput,
                    4,
                )
            },
            SessionInfo {
                turn_summary: Some(
                    "Added a token bucket to /login: 5 tries a minute per address, with tests."
                        .into(),
                ),
                diff: Some(Diff {
                    files: 3,
                    added: 84,
                    removed: 12,
                }),
                ..listed(
                    "turn",
                    "Add rate limits to /login",
                    "api",
                    StandingState::AwaitingInput,
                    12,
                )
            },
            running(
                "run1",
                "Migrate auth to OAuth 2.1",
                "api",
                3,
                "Bash · pnpm test auth",
            ),
            running(
                "run2",
                "Docs: release notes 0.17",
                "web",
                1,
                "Edit · docs/release-notes.md",
            ),
            listed("idle1", "Tidy the logs", "api", StandingState::Idle, 90),
            listed(
                "idle2",
                "Spike: SQLite cache",
                "web",
                StandingState::Idle,
                300,
            ),
            listed(
                "idle3",
                "Old release checklist",
                "web",
                StandingState::Idle,
                2_000,
            ),
        ]
    }

    fn usage(&self) -> PlanUsage {
        // Nearest its limit: the 5-hour window, resetting in 2 h 10 m.
        let in_minutes = |minutes: i64| now_ms() + minutes * 60_000;
        PlanUsage {
            five_hour: Some(UsageWindow {
                used_percent: 62,
                resets_at_ms: Some(in_minutes(130)),
            }),
            weekly: Some(UsageWindow {
                used_percent: 28,
                resets_at_ms: Some(in_minutes(3 * 24 * 60)),
            }),
        }
    }

    fn session(&self, id: &str) -> Option<LiveSession> {
        if id != SESSION {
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

    fn set_onlooked(&self, id: &str, onlooked: bool) {
        println!(
            "dev host: {id} {}",
            if onlooked {
                "watched"
            } else {
                "no longer watched"
            }
        );
    }

    fn set_push_token(&self, device: &EndpointId, key_id: u32, sealed: Vec<u8>) {
        println!(
            "dev host: push token from {} (key {key_id}, {} bytes)",
            kriyon_remote::message::hex(device),
            sealed.len()
        );
    }

    fn forget_push_token(&self, device: &EndpointId) {
        println!(
            "dev host: alerts off for {}",
            kriyon_remote::message::hex(device)
        );
    }

    fn entries(&self, id: &str, stamp: Option<u64>) -> EntriesBuilt {
        if id != SESSION {
            return EntriesBuilt::Unavailable(
                kriyon_remote::message::EntriesUnavailable::NoTranscript,
            );
        }
        // Opened while nobody was reading: the conversation starts from the
        // beginning. A second reader joins it where it is.
        let idle = self
            .last_read
            .lock()
            .replace(Instant::now())
            .is_none_or(|last| last.elapsed() > Duration::from_secs(5));
        if stamp.is_none() && idle {
            *self.reading_since.lock() = Instant::now();
        }
        let beat = self.reading_since.lock().elapsed().as_secs() / 2;
        let asking = self.asking.load(std::sync::atomic::Ordering::Relaxed);
        // The question coming or going is a change too.
        let now = beat * 2 + u64::from(asking);
        if stamp == Some(now) {
            return EntriesBuilt::Unchanged;
        }
        EntriesBuilt::Built {
            stamp: now,
            entries: conversation(beat, asking),
        }
    }

    fn projects(&self) -> Vec<ProjectInfo> {
        let project = |id: &str, name: &str, parked: bool| ProjectInfo {
            id: id.into(),
            name: name.into(),
            parked,
        };
        vec![
            project("api", "api-server", false),
            project("web", "website", false),
            project("vid", "video-tools", true),
        ]
    }

    fn project_folder(&self, _project_id: &str) -> ProjectFolder {
        ProjectFolder::NoSuchProject
    }

    /// A made-up home folder of three folders, each empty inside.
    fn list_folders(
        &self,
        path: Option<&str>,
    ) -> Result<kriyon_remote_link::host_runtime::FolderListing, RefuseReason> {
        const HOME: &str = "/Users/dev";
        let path = path.unwrap_or(HOME);
        let folder =
            |name: &str, is_git: bool, is_project: bool| kriyon_remote::message::FolderInfo {
                name: name.into(),
                is_git,
                is_project,
            };
        let folders = if path == HOME {
            vec![
                folder("api-server", true, true),
                folder("notes", false, false),
                folder("website", true, false),
            ]
        } else if path.starts_with(HOME) {
            Vec::new()
        } else {
            return Err(RefuseReason::FolderNotAllowed);
        };
        Ok(kriyon_remote_link::host_runtime::FolderListing {
            path: path.into(),
            folders,
            more: false,
        })
    }

    fn add_project(&self, path: &str, new_folder: Option<&str>) -> Result<String, RefuseReason> {
        Ok(new_folder.map_or_else(|| path.to_string(), |name| format!("{path}/{name}")))
    }

    fn started(
        &self,
        _device: &EndpointId,
        _request_id: &[u8; 16],
    ) -> Option<Result<String, RefuseReason>> {
        None
    }

    fn start_session(
        &self,
        _device: EndpointId,
        _start: RemoteStart,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, RefuseReason>> + Send>>
    {
        Box::pin(async { Err(RefuseReason::NotAllowed) })
    }

    fn device_input(
        &self,
        _id: &str,
        device: &EndpointId,
        role: Role,
        write: &PendingWrite,
        bytes: &[u8],
    ) -> Result<bool, RefuseReason> {
        let took = self
            .gate
            .lock()
            .device_write(device, Some(role), write, None)?;
        if took.change.is_some() {
            println!("dev host: the phone typed last");
        }
        self.tell(took.change);
        // What a shell would echo back.
        let typed = String::from_utf8_lossy(bytes).replace('\r', "\r\n");
        println!("dev host: typed {typed:?}");
        self.output(&typed);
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
        self.gate
            .lock()
            .device_write(device, Some(role), write, Some(size))?;
        Ok(true)
    }

    fn role_now(&self, _device: &EndpointId, connected: Role) -> Option<Role> {
        Some(connected)
    }

    fn release(&self, device: &EndpointId) {
        let change = self.gate.lock().release(*device).change;
        self.tell(change);
    }

    fn give_back(&self, id: &str, device: &EndpointId) {
        if id == SESSION {
            println!("dev host: the phone gave control back");
            self.release(device);
        }
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// A new device key and no relay; or, from the environment, a registered
/// key and its relay pass.
fn link_config() -> LinkConfig {
    let key = env("KRIYON_DEV_SECRET").map_or_else(
        kriyon_remote_link::endpoint::generate_secret_key,
        |text| {
            let bytes: Vec<u8> = (0..text.len())
                .step_by(2)
                .map(|at| {
                    u8::from_str_radix(&text[at..at + 2], 16).expect("KRIYON_DEV_SECRET is hex")
                })
                .collect();
            bytes.try_into().expect("KRIYON_DEV_SECRET is 32 bytes")
        },
    );
    let mut config = LinkConfig::new(key);
    if let (Some(url), Some(pass)) = (env("KRIYON_RELAY_URL"), env("KRIYON_RELAY_PASS")) {
        config.relay = Some(RelayAccess {
            url: url.parse().expect("KRIYON_RELAY_URL is a url"),
            pass,
        });
    }
    config
}

fn main() {
    let invite_file = std::env::args().nth(1);
    tauri::async_runtime::block_on(run(invite_file));
}

/// What the session's daemon is asked, answered at once: a snapshot from
/// the kept lines, or made-up earlier output for "Show earlier output".
fn answer_ask(app: &DevApp, answer: &Serve, ask: DaemonAsk) {
    match ask {
        DaemonAsk::Snapshot(requester) => {
            // A device's screen is wanted: none while it only reads entries.
            println!("dev host: a screen asked for ({requester})");
            let screen = app.snapshot();
            let _ = answer.on_event(
                SESSION,
                DaemonEvent::Snapshot {
                    id: requester,
                    bytes: &screen,
                },
            );
            let _ = answer.on_event(SESSION, DaemonEvent::SnapshotEnd { id: requester });
        }
        DaemonAsk::History(id) => {
            println!("dev host: the earlier output asked for ({id})");
            let earlier = earlier_output();
            let _ = answer.on_event(
                SESSION,
                DaemonEvent::History {
                    id,
                    bytes: &earlier,
                },
            );
            let _ = answer.on_event(SESSION, DaemonEvent::HistoryEnd { id });
        }
    }
}

async fn run(invite_file: Option<String>) {
    let mut gate = SessionGate::new(1, SIZE);
    gate.set_run(1);
    // It starts on its question, as its list entry says.
    gate.set_dialog(Dialog {
        showing: true,
        changed_at_seq: Some(0),
    });
    let app = Arc::new(DevApp {
        paired: Mutex::default(),
        gate: Mutex::new(gate),
        lines: Mutex::default(),
        serve: Mutex::default(),
        reading_since: Mutex::new(Instant::now()),
        asking: std::sync::atomic::AtomicBool::new(true),
        last_read: Mutex::default(),
    });
    let serve = Serve::new(Arc::clone(&app) as Arc<dyn ServeHost>);
    *app.serve.lock() = Some(serve.clone());
    // A snapshot asked for is answered at once, from the kept lines; so is
    // the earlier output, made up, for "Show earlier output".
    let snapshots = Arc::clone(&app);
    let answer = serve.clone();
    serve.attach(
        SESSION,
        move |ask| answer_ask(&snapshots, &answer, ask),
        || SIZE,
    );
    let _ = serve.on_event(SESSION, DaemonEvent::Hello { run: 1 });

    let host = Arc::new(
        Host::bind(
            &link_config(),
            Arc::clone(&app) as Arc<dyn PairedDevices>,
            60,
        )
        .await
        .expect("the dev host binds"),
    );
    // On our relay, its pairing code names the relay only once the host is on
    // it: a device that can reach it no other way needs that.
    if env("KRIYON_RELAY_URL").is_some() {
        let start = Instant::now();
        while host.addr().relay_urls().next().is_none() && start.elapsed() < Duration::from_secs(15)
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        println!("dev host: on the relay after {:?}", start.elapsed());
    }
    let runtime = Arc::new(RemoteRuntime::default());
    runtime.serve_with(serve.clone());
    let releaser = Arc::clone(&app);
    runtime
        .turn_on(HostSetup {
            host,
            on_code_wanted: Arc::new(|name| {
                println!("dev host: {name} wants to pair: type the code it shows, then Enter");
            }),
            on_device_gone: Arc::new(move |device| releaser.release(&device)),
            audit: Arc::new(|event| {
                let at_secs = u64::try_from(kriyon_remote_link::host_runtime::now_ms() / 1000)
                    .unwrap_or_default();
                println!("dev host: audit: {}", event.line(at_secs));
            }),
        })
        .await
        .expect("remote access comes up");
    let invite = runtime
        .start_pairing(Role::Controller)
        .await
        .expect("pairing starts")
        .to_qr_text();
    println!("dev host: pairing code:\n{invite}");
    if let Some(path) = invite_file {
        std::fs::write(&path, &invite).expect("the invite file is written");
        println!("dev host: written to {path}");
    }

    talk_and_beat(&app, &serve);

    // Codes typed here, one a line.
    let (codes_in, mut codes) = tokio::sync::mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if codes_in.send(line.trim().to_string()).is_err() {
                return;
            }
        }
    });
    while let Some(code) = codes.recv().await {
        // Not a code: the live session's question shows, or is answered.
        if code == "ask" || code == "answer" {
            app.set_asking(code == "ask");
            continue;
        }
        let keep = Arc::clone(&app);
        let outcome = runtime
            .enter_code(&code, &dev_host_name(), |device, _name, role| {
                keep.paired.lock().insert(device, role);
                true
            })
            .await;
        match outcome {
            Ok(CodeOutcome::Paired { name, .. }) => println!("dev host: paired with {name}"),
            other => println!("dev host: {other:?}"),
        }
    }
}

/// The session takes a step every two seconds, and devices hear the host's
/// heartbeat as the app's main loop sends it.
fn talk_and_beat(app: &Arc<DevApp>, serve: &Serve) {
    // The session takes a step every two seconds, as Claude Code shows it.
    let talker = Arc::clone(app);
    tauri::async_runtime::spawn(async move {
        let mut dice = Dice(0x2545_f491_4f6c_dd1d);
        loop {
            talker.output(&claude_step(&mut dice));
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });

    // Heartbeats, as the app's main loop sends them (every 3rd 2 s tick):
    // without them a device counts this host lost after 20 s and reconnects.
    let beating = serve.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(6)).await;
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            beating.heartbeat(now_ms);
        }
    });
}
