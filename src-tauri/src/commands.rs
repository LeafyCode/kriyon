//! Tauri commands for the session lifecycle: create, write, resize, close,
//! plus the transcript watch, worktree bootstrap, and past-session history
//! that ride along with a session's identity. The persistence, prompt,
//! settings, and window/tray command families that used to live in this file
//! now have their own homes — `store_cmd`, `prompt_cmd`, `settings_cmd`, and
//! `window_cmd` — split out purely by placement (same commands, same
//! behavior). `resolve_home` stays here rather than moving with any one
//! family because `completion_cmd`, `git_cmd`, and `links_cmd` all depend on
//! it too.

use kriyon_core::uds::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kriyon_core::session::{SessionId, SpawnSpec};

use crate::bootstrap_cmd::{bootstrap_worktree as run_bootstrap, BootstrapReport};
use crate::daemon_client::DaemonClient;
use crate::session_registry::{self, CreateInFlight};
use crate::{AppState, Session, StoreState};

const INITIAL_COLS: u16 = 80;
const INITIAL_ROWS: u16 = 24;
/// How long to wait for a freshly-spawned daemon's socket to become connectable.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// The daemon's file name beside the app: `kriyon-ptyd`, `.exe` on Windows.
const PTYD_NAME: &str = if cfg!(windows) {
    "kriyon-ptyd.exe"
} else {
    "kriyon-ptyd"
};

/// Resolve the `kriyon-ptyd` binary: `$KRIYON_PTYD_BIN`, else a sibling of the
/// app executable (where the bundler and the dev build both place it). On
/// Windows the sibling is run from its per-build copy in the run dir
/// ([`staged_ptyd`]), so an update can replace the installed one.
fn ptyd_binary(run: &Path) -> PathBuf {
    if let Ok(path) = std::env::var("KRIYON_PTYD_BIN") {
        return PathBuf::from(path);
    }
    let beside_app = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(PTYD_NAME)))
        .unwrap_or_else(|| PathBuf::from(PTYD_NAME));
    if cfg!(windows) {
        staged_ptyd(&beside_app, run).unwrap_or(beside_app)
    } else {
        let _ = run;
        beside_app
    }
}

/// The daemon to run on Windows: a copy of `source` kept in the run dir, one
/// folder per build of it (`<run>/bin/<size>-<modified>/kriyon-ptyd.exe`).
///
/// A daemon outlives the app — through a crash, a quit with work running, an
/// update. Windows can't replace a running program's file, so a daemon run
/// from the install folder would make every update fail for as long as any
/// session is open. Run from its own copy, the install folder is always free
/// to update; a newer build gets a new folder, and older folders go once no
/// daemon runs from them (removing a running program fails, and is skipped).
/// `None` when the copy can't be made; the caller then runs `source` itself.
fn staged_ptyd(source: &Path, run: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(source).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let bin = run.join("bin");
    let key = format!("{}-{modified:x}", meta.len());
    let dir = bin.join(&key);
    let staged = dir.join(PTYD_NAME);
    if !staged.is_file() {
        std::fs::create_dir_all(&dir).ok()?;
        // Copied beside, then renamed in: a daemon is never started from a
        // half-written file.
        let partial = dir.join(format!("{PTYD_NAME}.partial"));
        std::fs::copy(source, &partial).ok()?;
        std::fs::rename(&partial, &staged).ok()?;
    }
    if let Ok(entries) = std::fs::read_dir(&bin) {
        for entry in entries.flatten() {
            if entry.file_name() != key.as_str() {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    Some(staged)
}

/// This app's daemon run directory under `~/.claude/kriyon/` — `run` for the
/// released app, `run-<identifier>` for any other build, so two builds with
/// separate stores never see (and reap) each other's daemons. See
/// [`kriyon_core::daemon::run_dir_name`].
///
/// # Errors
/// Returns an error string if the configured bundle identifier is not a plain
/// identifier (it would otherwise be interpolated into a path).
pub(crate) fn run_dir<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    home: &Path,
) -> Result<PathBuf, String> {
    let name = kriyon_core::daemon::run_dir_name(&app.config().identifier)
        .ok_or_else(|| "invalid bundle identifier".to_string())?;
    Ok(kriyon_core::paths::kriyon_dir(home).join(name))
}

/// The path of a session's seed-prompt file, `<run>/<id>.prompt`, or `None` if
/// `id` is not a valid session id. Reuses `session_socket_path`'s validation
/// (which enforces path containment) and swaps the extension, so the prompt file
/// is guaranteed to sit beside the socket inside the run dir.
fn seed_prompt_path(run: &Path, id: &str) -> Option<PathBuf> {
    kriyon_core::daemon::session_socket_path(run, id).map(|s| s.with_extension("prompt"))
}

/// Spawn a detached daemon for `id` and wait for its socket to appear. The
/// daemon runs in its own process group so it outlives the app — the basis of
/// crash-survival. Its stderr goes to a per-session log for diagnosis; stdout is
/// discarded. The caller does the single real connect once the socket exists.
///
/// We deliberately do NOT probe the socket with a throwaway `connect` here: the
/// daemon accepts any connection as a client and replays-then-clears its
/// scrollback ring, so a probe would drain the boot output before the real
/// client connects. We wait on the socket *file* instead (`bind` == `listen` for
/// a `UnixListener`).
fn spawn_daemon(socket: &Path, run: &Path, id: &str, spec: &SpawnSpec) -> Result<(), String> {
    // A leftover socket file from an unclean prior exit must go before the new
    // daemon binds (the daemon also removes it) so we detect its re-creation.
    let _ = std::fs::remove_file(socket);
    // And its companion bridge's, so a stale one is never taken for live.
    if let Some(bridge) = crate::integration::bridge_socket(socket) {
        let _ = std::fs::remove_file(bridge);
    }

    let mut cmd = std::process::Command::new(ptyd_binary(run));
    cmd.arg("--socket")
        .arg(socket)
        .args(["--id", id, "--cwd", &spec.cwd, "--shell", &spec.shell]);
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    // Detach so the daemon outlives the app, with no inherited stdio pipe tying
    // it to the parent.
    detach_daemon(&mut cmd);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    // Keep the daemon's stderr for field diagnosis rather than discarding it.
    match std::fs::File::create(run.join(format!("{id}.log"))) {
        Ok(log) => {
            cmd.stderr(std::process::Stdio::from(log));
        }
        Err(_) => {
            cmd.stderr(std::process::Stdio::null());
        }
    }
    cmd.spawn().map_err(|e| format!("spawn daemon: {e}"))?;

    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    loop {
        if socket.exists() {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err("daemon socket never appeared".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Start the daemon in its own process group, so a signal to the app's group
/// (a dev build's Ctrl-C) never reaches it.
#[cfg(unix)]
fn detach_daemon(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    cmd.process_group(0);
}

/// Start the daemon with no console window and in its own process group, so a
/// console Ctrl-C aimed at the app never reaches it. Windows doesn't end a child
/// with its parent, so this is all detaching takes.
#[cfg(windows)]
fn detach_daemon(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | crate::spawn::CREATE_NO_WINDOW);
}

/// Write `<dir>/<name>` with owner-only permissions (`0600` on unix).
///
/// The file is created fresh inside the freshly-`mkdir`'d (0700) temp dir, so
/// no other user can read or tamper with the rc we are about to source.
fn write_private_rc(dir: &Path, name: &str, contents: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let path = dir.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())
}

/// Payload for the `session-hooks-off` event: the settings scope that turns
/// Kriyon's hooks off for a session, or `None` when they run.
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct HooksOffUpdate {
    session_id: String,
    scope: Option<kriyon_core::hooks::HooksOff>,
}

/// Record [Hooks off] on the session's runtime — so a stale status can't light
/// the menu-bar badge or count as running — and tell the frontend.
fn note_hooks_off(
    app: &tauri::AppHandle,
    state: &AppState,
    id: &str,
    scope: Option<kriyon_core::hooks::HooksOff>,
) {
    state
        .runtimes
        .lock()
        .entry(SessionId(id.to_string()))
        .or_default()
        .note_hooks_off(scope.is_some());
    crate::refresh_needs_you_badge(app);
    let _ = tauri::Emitter::emit(
        app,
        "session-hooks-off",
        HooksOffUpdate {
            session_id: id.to_string(),
            scope,
        },
    );
}

/// The folder a session's shell starts in: `cwd` from the webview (empty means
/// HOME), refused unless it is a [Checked folder] inside an [Approved root]
/// (ADR-0058). Returns the spelling as given, not the canonical form: Claude
/// keys its transcripts by the folder it starts in, so resuming needs the same
/// spelling. That is safe because the check refuses `.` and `..` parts, so the
/// given spelling and the checked canonical form name the same directory.
fn session_cwd(store: &StoreState, cwd: &str, home: &Path) -> Result<String, String> {
    let cwd = kriyon_core::shellinit::SpawnPlan::new(cwd, home, None).cwd;
    crate::folder_cmd::validate_cwd(store, Path::new(&cwd))?;
    Ok(cwd)
}

/// Create a new pty-backed session in `cwd`, streaming its output to
/// `on_output`. A fresh shell starts only in a [Checked folder] inside an
/// [Approved root] (see [`session_cwd`]).
///
/// The `id` is supplied by the frontend (the store's session UUID) and is used
/// verbatim as the `SessionId`, so the pty, the transcript watcher, the status
/// tracker, and the pending-ask cache all key on the same id and
/// `close_session(id)` tears them all down together.
///
/// Returns `true` if it reattached to a daemon that survived a previous app
/// run, or took over a session a device started, and `false` if it spawned
/// a fresh daemon.
///
/// # Errors
/// As [`open_session`].
#[tauri::command]
pub async fn create_session(
    app: tauri::AppHandle,
    id: String,
    cwd: String,
    // Channel<Vec<u8>> rather than Channel<&[u8]>: the reader callback is
    // `'static`, so it cannot capture a borrowed-lifetime channel. The reader
    // reads each chunk straight into an owned `Vec`, so the callback moves that
    // buffer into the channel with no extra copy.
    on_output: tauri::ipc::Channel<Vec<u8>>,
    // Foreground-busy transitions (a command starts/stops in the shell), pushed
    // by the daemon and forwarded to the frontend so a Project terminal can show
    // and confirm running processes.
    on_busy: tauri::ipc::Channel<bool>,
    // Fired once if the session dies underneath the app (the shell exited or
    // the daemon crashed), so the UI can surface it instead of leaving a
    // silently wedged pane. Never fired for an app-initiated close/handover.
    on_exit: tauri::ipc::Channel<bool>,
) -> Result<bool, String> {
    let sink = std::sync::Arc::new(crate::session_start::WindowSink {
        output: on_output,
        busy: on_busy,
        exit: on_exit,
    });
    open_session(&app, id, cwd, sink).await
}

/// Open session `id`'s shell in `cwd`, its output going to `sink`: reattach
/// to its daemon if one survived, else spawn one. A session already open
/// whose shell is alive (one a device started) only changes sink: a window
/// takes over its output and is sent the screen.
///
/// Returns `true` if the shell was already running (reattached or taken
/// over), and `false` if it spawned a fresh daemon.
///
/// # Errors
/// Returns an error string if writing the temporary `ZDOTDIR` fails, the daemon
/// cannot be spawned, the session id is invalid, or `cwd` fails the
/// folder check.
// The reattach fast-path, the fresh-daemon path, and the full callback wiring
// are one cohesive lifecycle; splitting them across helpers would scatter the
// session-creation story rather than clarify it.
#[allow(clippy::too_many_lines)]
pub(crate) async fn open_session(
    app: &tauri::AppHandle,
    id: String,
    cwd: String,
    sink: std::sync::Arc<dyn crate::session_start::SessionSink>,
) -> Result<bool, String> {
    use tauri::Manager as _;
    let app = app.clone();
    let state = app.state::<AppState>();
    let viewer = sink.viewer();
    let slot = std::sync::Arc::new(crate::session_start::SinkSlot::new(std::sync::Arc::clone(
        &sink,
    )));
    let busy_slot = std::sync::Arc::clone(&slot);
    let output_slot = std::sync::Arc::clone(&slot);
    let exit_slot = std::sync::Arc::clone(&slot);
    // Every byte the session's pty produces passes here as soon as it is read —
    // even while the webview is too far behind to take it — which makes it the one
    // place that knows whether the session has actually stopped printing. The
    // notification path reads that to confirm a turn really settled before it
    // pings — a hook alone cannot tell "done" from "mid-sentence", because hook
    // events and pty bytes arrive on separate channels with no ordering between
    // them. See `SessionRuntime::notify_ready`.
    let output_app = app.clone();
    let output_id = SessionId(id.clone());
    // `claude` exits at startup when the org forbids the companion folder; the
    // message is the only sign, so the output is watched for it.
    let refusal = parking_lot::Mutex::new(kriyon_core::integration::RefusalWatch::default());
    // Every frame from the daemon, in order, before the webview's pacing. A
    // repaint (`Screen`) is not output the session made, so neither the
    // "still painting" clock nor the refusal watch counts it.
    let event_callback = move |event: kriyon_core::daemon::DaemonEvent<'_>| {
        crate::remote_host_rt::on_event(&output_app, &output_id, event);
        match event {
            kriyon_core::daemon::DaemonEvent::Output(bytes) => {
                {
                    use tauri::Manager as _;
                    let state = output_app.state::<AppState>();
                    let mut runtimes = state.runtimes.lock();
                    if let Some(runtime) = runtimes.get_mut(&output_id) {
                        runtime.note_pty_output(Instant::now());
                    }
                }
                if refusal.lock().feed(bytes) {
                    let app = output_app.clone();
                    std::thread::spawn(move || crate::integration::note_sideload_refused(&app));
                }
            }
            kriyon_core::daemon::DaemonEvent::Busy(busy) => busy_slot.busy(busy),
            kriyon_core::daemon::DaemonEvent::Dialog(dialog) => {
                crate::status_rt::note_screen_dialog(&output_app, &output_id, dialog.open);
            }
            _ => {}
        }
    };
    // Output and repaints on their way to the webview, paced by `report_drained`.
    let output_callback = move |bytes: Vec<u8>| output_slot.output(bytes);
    // The session died underneath the app. Record it on the [Session runtime]
    // *first*: nothing else can retire the tracker's last word (a killed
    // `claude` fires no closing hook), so until this lands the menu bar counts
    // a dead tree as running and its tray row still asks for attention. The
    // frontend then learns through its own channel as before — the pane wants
    // it immediately, and its store's copy is a mirror, not the only one.
    let exit_app = app.clone();
    let exit_id = SessionId(id.clone());
    let exit_callback = move || {
        {
            use tauri::Manager as _;
            let state = exit_app.state::<AppState>();
            let mut runtimes = state.runtimes.lock();
            if let Some(runtime) = runtimes.get_mut(&exit_id) {
                runtime.note_exited(Instant::now());
            }
        }
        crate::refresh_needs_you_badge(&exit_app);
        // Devices watching it hear its stream end; a revived session is served
        // afresh, and they open it again.
        crate::remote_host_rt::detach(&exit_app, &exit_id);
        if let Ok(home) = crate::commands::resolve_home(&exit_app) {
            crate::activity_rt::note_session_exited(&exit_app, &home, &exit_id.0);
        }
        exit_slot.exited();
    };

    // Resolve the per-session daemon socket under ~/.claude/kriyon/run. The id
    // is validated before it is interpolated into the path (trust boundary).
    let home = {
        use tauri::Manager as _;
        app.path()
            .home_dir()
            .ok()
            .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
            .ok_or_else(|| "cannot resolve HOME".to_string())?
    };
    let run = run_dir(&app, &home)?;
    std::fs::create_dir_all(&run).map_err(|e| e.to_string())?;
    let socket = kriyon_core::daemon::session_socket_path(&run, &id)
        .ok_or_else(|| "invalid session id".to_string())?;

    // Say up front whether this session's status can be known at all: with
    // Kriyon's hooks turned off in settings, no status or usage ever arrives,
    // and the UI must show "unavailable" rather than a confident idle
    // (ADR-0029). Only a scope name crosses back, never file contents. Read
    // from the folder the shell will really start in (an empty `cwd` means
    // HOME), only once the id is known to be valid, and never from a folder
    // that fails the check (ADR-0058).
    //
    // A failed check is held until a fresh shell would start: a daemon still
    // live from the last run already has its shell, so it reattaches even
    // when its folder has since gone or lost its project.
    let checked_cwd = {
        use tauri::Manager as _;
        session_cwd(&app.state::<StoreState>(), &cwd, &home)
    };
    let kriyon_off = {
        let integration = state.integration.lock();
        kriyon_core::integration::kriyon_hooks_off(
            integration.prefs,
            integration.applied.route,
            crate::hooks::hook_command_for(&home).is_some(),
        )
    };
    note_hooks_off(
        &app,
        &state,
        &id,
        kriyon_off.or_else(|| {
            checked_cwd
                .as_deref()
                .ok()
                .and_then(|folder| crate::hooks::hooks_off_for(&home, Path::new(folder)))
        }),
    );

    // Crash-survival fast path: if a daemon is already live for this id, reattach
    // to it with that very connection (no throwaway probe, no second shell, no
    // ZDOTDIR work — the running shell already has its own). A failed connect is
    // not yet proof the daemon is gone: `recover_unreachable_daemon` retries one
    // that is demonstrably alive, and retires it if it can never be reached, so
    // the spawn below never unlinks a live daemon's socket out from under it.
    //
    // A create supersedes any earlier close of the same id (un-archiving reuses
    // it), so the mark is cleared up front; a close that lands *during* this
    // create sets it again, and is honoured where the client is registered.
    state
        .closed_mid_create
        .lock()
        .remove(&SessionId(id.clone()));
    // Already open with a live shell (a session a device started, or a
    // window that reloaded): this window takes over its output, from an empty
    // gate (anything the old sink had in flight will never be reported), and
    // is sent the screen. It keeps its daemon client, so the devices watching
    // it see no gap.
    let taken = {
        let sessions = state.sessions.lock();
        sessions.get(&SessionId(id.clone())).and_then(|session| {
            let live = session.sink.as_ref().filter(|live| !live.is_exited())?;
            live.replace(std::sync::Arc::clone(&sink));
            Some(std::sync::Arc::clone(&session.engine))
        })
    };
    if let Some(engine) = taken {
        engine.set_viewer(viewer);
        if viewer {
            let _ = engine.request_repaint();
        }
        return Ok(true);
    }
    // Served to remote devices from its daemon's first frame on; no longer
    // if this start fails.
    let served = crate::remote_host_rt::attach(&app, &SessionId(id.clone()));
    // Open the window a close can mark. Cleared however this returns.
    let _in_flight = CreateInFlight::begin(&state, &SessionId(id.clone()));
    let live = if let Ok(stream) = UnixStream::connect(&socket) {
        Some(stream)
    } else {
        // Off the async worker: recovery polls the process table and can wait
        // seconds for a wedged daemon to go.
        let may_retire = crate::daemon_rt::owns_run_dir(&app);
        let (recover_id, recover_socket) = (id.clone(), socket.clone());
        // A live daemon this instance may not retire is an error, not a clear
        // path: `spawn_daemon` below unlinks the socket before binding, which
        // would strand it. Refusing leaves it reachable by its real client.
        tauri::async_runtime::spawn_blocking(move || {
            crate::daemon_rt::recover_unreachable_daemon(&recover_id, &recover_socket, may_retire)
        })
        .await
        .map_err(|e| e.to_string())??
    };
    if let Some(stream) = live {
        // A daemon that survived an app restart serves its bridge, if it was
        // started with one.
        if crate::integration::bridge_socket(&socket)
            .is_some_and(|b| UnixStream::connect(b).is_ok())
        {
            state.bridged.lock().insert(SessionId(id.clone()));
        }
        let engine = DaemonClient::from_stream(
            stream,
            SessionId(id.clone()),
            event_callback,
            output_callback,
            exit_callback,
        )
        .map_err(|e| e.to_string())?;
        engine
            .attach(INITIAL_COLS, INITIAL_ROWS)
            .map_err(|e| e.to_string())?;
        // The writer keeps the host's size, to give it back when a device
        // that resized the session lets go.
        state
            .writers
            .note_host_size(&SessionId(id.clone()), (INITIAL_COLS, INITIAL_ROWS));
        // A device that holds its own size keeps it across the reattach.
        state.writers.sync_screen(
            &SessionId(id.clone()),
            &engine,
            (INITIAL_COLS, INITIAL_ROWS),
        );
        if !viewer {
            engine.set_viewer(false);
        }
        register_session(&app, &state, SessionId(id), engine, None, true, slot)?;
        served.keep();
        return Ok(true);
    }

    // Fresh session: the pure launch policy (cwd, shell, zsh-ness) lives in
    // kriyon-core::shellinit, unit-tested without a Tauri runtime; the IO
    // (private ZDOTDIR tempdir, daemon spawn, connect) stays here.
    let shell_cwd = checked_cwd?;
    let plan = kriyon_core::shellinit::SpawnPlan::new(
        &shell_cwd,
        &home,
        std::env::var("SHELL").ok().as_deref(),
    );

    // zsh OSC 133 injection: point ZDOTDIR at a private temp dir whose .zshrc
    // sources the user's real config and adds shell-integration hooks. Because
    // that .zshrc is then sourced into the user's shell, the path must NOT be
    // predictable or shared — a local attacker who could pre-create it (symlink
    // or malicious rc) would gain code execution. We use `tempfile` (random
    // suffix, O_EXCL `mkdir`, 0700 dir) and write the rc with mode 0600. The
    // `TempDir` handle is owned by the `Session` so it is removed on close.
    // Resolve the user's *real* ZDOTDIR, seeing through any Kriyon wrapper we
    // may have inherited (nested session, or a dev build launched from a Kriyon
    // terminal). Without this, a nested Kriyon chains onto the parent wrapper —
    // sourcing the wrong .zshrc and pinning history to a throwaway temp dir.
    let user_zdotdir = if plan.needs_zdotdir {
        kriyon_core::shellinit::resolve_user_zdotdir(
            std::env::var("KRIYON_USER_ZDOTDIR").ok().as_deref(),
            std::env::var("ZDOTDIR").ok().as_deref(),
        )
    } else {
        None
    };

    let zdotdir = if plan.needs_zdotdir {
        let zplan = kriyon_core::shellinit::build_zdotdir(user_zdotdir.as_deref());
        let dir = tempfile::Builder::new()
            .prefix("kriyon-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        // Write all four wrapper startup files, not just .zshrc: with ZDOTDIR
        // redirected here, zsh reads .zshenv/.zprofile/.zshrc/.zlogin from this
        // dir, so each must re-source the user's real counterpart or it never
        // loads (e.g. ~/.zshenv's cargo PATH addition). See `build_zdotdir`.
        write_private_rc(dir.path(), ".zshenv", &zplan.zshenv).map_err(|e| e.to_string())?;
        write_private_rc(dir.path(), ".zprofile", &zplan.zprofile).map_err(|e| e.to_string())?;
        write_private_rc(dir.path(), ".zshrc", &zplan.zshrc).map_err(|e| e.to_string())?;
        write_private_rc(dir.path(), ".zlogin", &zplan.zlogin).map_err(|e| e.to_string())?;
        Some(dir)
    } else {
        None
    };

    // Gate Kriyon's Claude Code hook on this session (KRIYON_SESSION), plus the
    // private ZDOTDIR when one was created. Setting them in the daemon's spawn
    // env means every `claude` launched in this shell — by launchClaudeOnce, by
    // hand, or after a reattach — inherits them.
    let env = kriyon_core::shellinit::spawn_env(
        &id,
        zdotdir
            .as_ref()
            .map(|d| d.path().to_string_lossy())
            .as_deref(),
        user_zdotdir.as_deref(),
        &home.to_string_lossy(),
    );

    // The companion folder, loaded only in Kriyon's sessions (the [Integration]'s
    // plugin route): every `claude` this shell starts picks up Kriyon's hooks
    // without any entry in the user's settings.
    // What the [Integration] adds to this shell: the companion folder, and
    // the bridge socket when the companion is on.
    let launch = crate::integration::prepare_launch(&app, &home, &socket);
    let mut env = env;
    env.extend(launch.env);
    if launch.bridged {
        state.bridged.lock().insert(SessionId(id.clone()));
    } else {
        state.bridged.lock().remove(&SessionId(id.clone()));
    }

    let spec = SpawnSpec {
        cwd: plan.cwd,
        shell: plan.shell,
        env,
    };

    spawn_daemon(&socket, &run, &id, &spec)?;
    let engine = DaemonClient::connect(
        &socket,
        SessionId(id.clone()),
        event_callback,
        output_callback,
        exit_callback,
    )
    .map_err(|e| e.to_string())?;
    engine
        .attach(INITIAL_COLS, INITIAL_ROWS)
        .map_err(|e| e.to_string())?;
    // The writer keeps the host's size (see the reattach path).
    state
        .writers
        .note_host_size(&SessionId(id.clone()), (INITIAL_COLS, INITIAL_ROWS));
    // A device that holds its own size keeps it across the reattach.
    state.writers.sync_screen(
        &SessionId(id.clone()),
        &engine,
        (INITIAL_COLS, INITIAL_ROWS),
    );
    if !viewer {
        engine.set_viewer(false);
    }
    register_session(&app, &state, SessionId(id), engine, zdotdir, false, slot)?;
    served.keep();

    Ok(false)
}

/// Register a freshly connected client as `id`'s session — unless the session
/// was closed while this create was still in flight. Spawning a daemon takes a
/// moment, and a close in that window finds no client to stop; registering one
/// afterwards would resurrect a session whose row is already gone, owned by
/// nothing but this map and so never reaped. Stop the daemon instead.
fn register_session(
    app: &tauri::AppHandle,
    state: &AppState,
    id: SessionId,
    engine: DaemonClient,
    zdotdir: Option<tempfile::TempDir>,
    reattached: bool,
    sink: std::sync::Arc<crate::session_start::SinkSlot>,
) -> Result<(), String> {
    if state.closed_mid_create.lock().remove(&id) {
        crate::daemon_rt::stop_held(crate::daemon_rt::owns_run_dir(app), &engine);
        return Err("session was closed while it was starting".to_string());
    }
    let engine = std::sync::Arc::new(engine);
    crate::remote_host_rt::note_engine(app, &id, &engine);
    state.sessions.lock().insert(
        id,
        Session {
            sink: Some(sink),
            ..Session::new(engine, zdotdir, reattached)
        },
    );
    Ok(())
}

/// Write a first prompt (a [Handoff prompt], a follow-up's task) to session
/// `id`'s path-contained prompt file and return its absolute path, for the
/// launch command to read (see `kriyon_core::claude_launch`). The id is
/// validated before it touches the path.
fn write_seed_prompt<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
    text: &str,
) -> Result<String, String> {
    let home = {
        use tauri::Manager as _;
        app.path()
            .home_dir()
            .ok()
            .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
            .ok_or_else(|| "cannot resolve HOME".to_string())?
    };
    let run = run_dir(app, &home)?;
    std::fs::create_dir_all(&run).map_err(|e| e.to_string())?;
    let path = seed_prompt_path(&run, id).ok_or_else(|| "invalid session id".to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

/// A [Nested session]'s report address, from the webview.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportArg {
    pub to: String,
    pub from: String,
    #[serde(default)]
    pub split_off: bool,
}

/// What launching `claude` into a session came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LaunchOutcome {
    /// Launched; `resuming` when it resumes a conversation (which can fail).
    Launched { resuming: bool },
    /// Launched fresh, but the seed prompt's file couldn't be written: the
    /// first prompt was lost.
    SeedDropped,
    /// The command never reached the shell; nothing started.
    WriteFailed,
    /// The shell outlived the app and already runs `claude`.
    Reattached,
    /// No such session, or `claude` was already launched into its shell.
    Skipped,
}

/// Launch `claude` into session `id`'s shell, once per shell: resuming its
/// conversation, or fresh with a seed prompt and a [Nested session]'s report
/// address. What is typed is decided in `kriyon_core::claude_launch`; ids
/// that aren't bare tokens are never typed.
pub(crate) fn launch_claude_in<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
    id: &SessionId,
    claude_session_id: Option<String>,
    seed: Option<&str>,
    report: Option<ReportArg>,
) -> LaunchOutcome {
    use kriyon_core::claude_launch::{claude_command, resumes, LaunchPlan, Report};
    use std::sync::atomic::Ordering;
    let (engine, reattached) = {
        let sessions = state.sessions.lock();
        let Some(session) = sessions.get(id) else {
            return LaunchOutcome::Skipped;
        };
        // Claimed before anything is written, so a second ask is a no-op.
        if session.launched.swap(true, Ordering::AcqRel) {
            return LaunchOutcome::Skipped;
        }
        (std::sync::Arc::clone(&session.engine), session.reattached)
    };
    if reattached {
        return LaunchOutcome::Reattached;
    }
    let mut plan = LaunchPlan {
        claude_session_id,
        seed_path: None,
        report: report.map(|report| Report {
            to: report.to,
            from: report.from,
            split_off: report.split_off,
        }),
        shell: session_shell(),
    };
    let resuming = resumes(&plan);
    let mut seed_dropped = false;
    if let Some(seed) = seed.filter(|seed| !resuming && !seed.trim().is_empty()) {
        match write_seed_prompt(app, &id.0, seed) {
            // A path the command couldn't quote safely (a home folder with
            // `$` in it) is never typed: the prompt is dropped, and said so.
            Ok(path) if kriyon_core::claude_launch::safe_path(&path, plan.shell) => {
                plan.seed_path = Some(path);
            }
            Ok(path) => {
                let _ = std::fs::remove_file(path);
                seed_dropped = true;
            }
            Err(_) => seed_dropped = true,
        }
    }
    // Kriyon types it, not the person: control stays where it is, so a
    // device that started the session may type at once.
    if state
        .writers
        .app_write(id, engine.as_ref(), claude_command(&plan).as_bytes())
        .is_err()
    {
        // Nothing started: the prompt file nothing will read goes, and the
        // shell may be launched into on the next try.
        if let Some(path) = &plan.seed_path {
            let _ = std::fs::remove_file(path);
        }
        if let Some(session) = state.sessions.lock().get(id) {
            session.launched.store(false, Ordering::Release);
        }
        return LaunchOutcome::WriteFailed;
    }
    if seed_dropped {
        LaunchOutcome::SeedDropped
    } else {
        LaunchOutcome::Launched { resuming }
    }
}

/// [`launch_claude_in`], for the webview: off the main thread, since it
/// writes a file and the shell's socket.
///
/// # Errors
/// Only if the blocking pool fails; what happened is the [`LaunchOutcome`].
#[tauri::command]
pub async fn launch_claude(
    app: tauri::AppHandle,
    id: String,
    claude_session_id: Option<String>,
    seed: Option<String>,
    report: Option<ReportArg>,
) -> Result<LaunchOutcome, String> {
    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager as _;
        launch_claude_in(
            &app,
            &app.state::<AppState>(),
            &SessionId(id),
            claude_session_id,
            seed.as_deref(),
            report,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

/// Start a fresh `claude` in session `id`, whose resume failed (its
/// conversation expired): the same shell, a plain launch.
///
/// # Errors
/// An unknown session, or a write that failed.
#[tauri::command]
pub async fn start_fresh_claude(app: tauri::AppHandle, id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager as _;
        let state = app.state::<AppState>();
        let id = SessionId(id);
        let engine = engine_of(&state, &id)?;
        let command =
            kriyon_core::claude_launch::claude_command(&kriyon_core::claude_launch::LaunchPlan {
                shell: session_shell(),
                ..kriyon_core::claude_launch::LaunchPlan::default()
            });
        state
            .writers
            .host_write(&id, engine.as_ref(), command.as_bytes())
            .map(|_took| ())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The language of a session's shell, for its launch line (PowerShell on
/// Windows, or wherever `$SHELL` is pwsh).
pub(crate) fn session_shell() -> kriyon_core::shellinit::ShellLanguage {
    kriyon_core::shellinit::session_shell(std::env::var("SHELL").ok().as_deref())
}

/// Write the raw request body to the session's stdin.
///
/// The frontend sends terminal input as a raw byte payload (not a JSON number
/// array) with the session id in the `x-session-id` header — see
/// `writeStdin` in `src/ipc/bridge.ts`. Both inputs cross the trust boundary,
/// so both are validated here.
///
/// # Errors
/// Returns an error string if the body is not raw bytes, the `x-session-id`
/// header is missing/invalid, the session is unknown, or the write fails.
// Signature is dictated by Tauri's command macro (State + by-value args).
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn write_stdin(
    state: tauri::State<'_, AppState>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let tauri::ipc::InvokeBody::Raw(data) = request.body() else {
        return Err("write_stdin body must be raw bytes".to_string());
    };
    let id = request
        .headers()
        .get("x-session-id")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| "missing x-session-id header".to_string())?;
    let id = SessionId(id.to_owned());
    // Cloned out, so the write happens with the sessions lock released.
    let engine = engine_of(&state, &id)?;
    state
        .writers
        .host_write(&id, engine.as_ref(), data)
        .map(|_took| ())
}

/// The engine of session `id`, cloned out from under the sessions lock.
pub(crate) fn engine_of(
    state: &AppState,
    id: &SessionId,
) -> Result<std::sync::Arc<crate::daemon_client::DaemonClient>, String> {
    state
        .sessions
        .lock()
        .get(id)
        .map(|session| std::sync::Arc::clone(&session.engine))
        .ok_or_else(|| "session not found".to_string())
}

/// The user stopped the session's turn with Esc (the frontend saw the proof:
/// an interrupt row, or a prompt the CLI took back). Claude Code fires no hook
/// for an interrupt, so this is what ends the `Running` status.
///
/// # Errors
/// Returns an error string if the id is invalid or the session is unknown.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn note_interrupted(app: tauri::AppHandle, id: String) -> Result<(), String> {
    note_turn_over(
        &app,
        id,
        kriyon_core::runtime::SessionRuntime::note_user_interrupt,
    )
}

/// The transcript recorded the session's turn ending, at `ended_ms`, while
/// its status still says `Running` (the frontend saw the `turn_duration`
/// row, or an interrupt row when `interrupted`). Settled as the missed `Stop`
/// or Esc would have — if that end came after the newest prompt; the runtime
/// decides.
///
/// # Errors
/// Returns an error string if the id is invalid or the session is unknown.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn note_turn_ended(
    app: tauri::AppHandle,
    id: String,
    ended_ms: i64,
    interrupted: bool,
) -> Result<(), String> {
    note_turn_over(&app, id, move |runtime| {
        runtime.note_turn_ended(ended_ms, interrupted);
    })
}

fn note_turn_over(
    app: &tauri::AppHandle,
    id: String,
    settle: impl FnOnce(&mut kriyon_core::runtime::SessionRuntime),
) -> Result<(), String> {
    use tauri::Manager as _;
    kriyon_core::daemon::check_session_id(&id)?;
    let id = SessionId(id);
    {
        let state = app.state::<AppState>();
        if !state.sessions.lock().contains_key(&id) {
            return Err("session not found".to_string());
        }
        session_registry::with_runtime(&state, &id, settle);
    }
    crate::status_rt::recompute_and_emit(app, &id);
    Ok(())
}

/// Ask the session's daemon to resend its screen snapshot. Called when a
/// terminal component (re)attaches to an already-live session: the fresh xterm
/// is blank and the socket-level attach repaint happened before it existed.
/// Looking the session up by `id` IS the validation (trust boundary).
///
/// # Errors
/// Returns an error string if the session is unknown or the write fails.
// Signature is dictated by Tauri's command macro (State + by-value args).
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn request_repaint(state: tauri::State<'_, AppState>, id: String) -> Result<(), String> {
    let sessions = state.sessions.lock();
    let session = sessions
        .get(&SessionId(id))
        .ok_or_else(|| "session not found".to_string())?;
    session.engine.request_repaint().map_err(|e| e.to_string())
}

/// Resize the session's pty to `cols` x `rows`.
///
/// # Errors
/// Returns an error string if the size is out of range
/// ([`kriyon_core::session::check_screen_size`]), the session is unknown or
/// the resize fails.
// Signature is dictated by Tauri's command macro (State + by-value args).
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn resize_pty(
    state: tauri::State<'_, AppState>,
    id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    // Checked here as well as in the daemon, so a bad size from the webview
    // is refused before a frame is sent, and the command returns the error.
    kriyon_core::session::check_screen_size(cols, rows).map_err(|e| e.to_string())?;
    let id = SessionId(id);
    let engine = engine_of(&state, &id)?;
    state
        .writers
        .host_resize(&id, engine.as_ref(), (cols, rows))
}

/// Session `id`'s screen size as its own view here takes it now: what the
/// `session-screen` event last told, for a terminal that mounts after it (a
/// device's size may already stand, and the event comes only on a change).
///
/// # Errors
/// Returns an error string if the session is unknown.
// Signature is dictated by Tauri's command macro (State + by-value args).
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn session_screen(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<crate::session_writer::HostScreen, String> {
    let id = SessionId(id);
    // Only a session this run holds: asking after any other id would make a
    // gate for it.
    engine_of(&state, &id)?;
    Ok(state.writers.screen_of(&id))
}

/// Close the session, removing it from state and [Tree stop]ping its daemon —
/// whether or not this run ever attached to it.
///
/// `async` so the stopping half never runs on the main thread. Releasing the
/// state and clearing the row is immediate — that is what the UI is waiting
/// for — but taking the [Run dir] lock, connecting to a socket and (for a
/// session this run never attached to) forking `ps` are unbounded, and a
/// synchronous Tauri command runs on the main thread, where they freeze the
/// window for as long as they take.
///
/// # Errors
/// Returns an error string if the id is invalid, HOME cannot be resolved, or the
/// close fails. An id with no live daemon is already closed, not an error.
#[tauri::command]
pub async fn close_session(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    use tauri::Manager as _;

    let session_id = SessionId(id);
    let session = session_registry::forget(&state, &session_id);
    crate::remote_host_rt::detach(&app, &session_id);
    // Clear the persisted sleep mark too, so a closed session is never restored
    // asleep on the next launch. Best-effort: the launch-time reconcile also
    // drops a mark whose daemon is gone, so a missed write self-heals.
    if let Err(e) = app
        .state::<StoreState>()
        .0
        .lock()
        .set_sleep_state(&session_id.0, None)
    {
        eprintln!(
            "kriyon: failed to clear sleep mark on close session={} ({e})",
            session_id.0
        );
    }
    // Closing a waiting/asking session drops the menu-bar count; refresh it now
    // rather than leaving a stale badge until the next ticker pass.
    crate::refresh_needs_you_badge(&app);

    // The id is about to name a socket; prove it safe first (trust boundary).
    kriyon_core::daemon::check_session_id(&session_id.0)?;
    let run = run_dir(&app, &resolve_home(&app)?)?;
    // The session's run files stay: the daemon is still stopping, and once it is
    // gone the housekeeping pass sweeps them and, with them, every other file
    // the session left (`daemon_rt::forget_closed`).

    // Everything from here is unbounded IO: the run-dir lock, a socket connect,
    // possibly a `ps`. Off the main thread.
    let stop_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let owns_run_dir = crate::daemon_rt::owns_run_dir(&stop_app);
        let Some(session) = session else {
            // Never attached this run — a session restored from the store whose
            // pane never mounted — or one whose `create_session` is still in
            // flight (already marked above).
            //
            // No client holds it, but its daemon may well be alive, so "not
            // found" must still mean "stop it", never "nothing to do". Only the
            // run dir's owner may: a frame sent to a daemon another instance is
            // using would be obeyed later, when that instance next let go.
            if owns_run_dir {
                crate::daemon_rt::stop_unattached(&run, &session_id.0);
            }
            return;
        };
        // Dropping `session` afterwards removes the temporary ZDOTDIR.
        crate::daemon_rt::stop_held(owns_run_dir, &session.engine);
    })
    .await
    .map_err(|e| e.to_string())
}

/// "Sleep idle sessions now": put every quiescent session to sleep at once,
/// whatever the auto-sleep setting — the user asking for memory back without
/// quitting. A session mid-turn, on screen, or running a subagent or background
/// shell is never touched; each slept session wakes with `claude --resume` the
/// moment it is opened. Returns how many were told to stop.
///
/// `async` for the same reason as [`close_session`]: the pass reads the process
/// table (a `ps` fork on a cache miss) and the store, which a synchronous
/// command would do on the main thread.
///
/// # Errors
/// Returns an error string only if the blocking task itself fails to join.
#[tauri::command]
pub async fn sleep_idle_sessions(app: tauri::AppHandle) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || crate::sleep_rt::sleep_idle_now(&app))
        .await
        .map_err(|e| e.to_string())
}

/// Acknowledge that `bytes` of a session's output have drained from the
/// frontend's terminal sink.
///
/// The frontend calls this as it flushes bytes into xterm. The session's
/// [Output gate] then lets the reader go on, releases output it held while the
/// webview was behind, or asks the daemon for a repaint (ADR-0059). Looking the
/// session up by `id` IS the validation — an unknown id returns an error and is
/// never trusted further.
///
/// Async, and the work goes to the blocking pool: a sync command runs on the
/// main thread, and this one can wait on the reader's lock, hand the webview a
/// slice of held output, or write a repaint request to the daemon.
///
/// # Errors
/// Returns an error string if the session is unknown.
// Signature is dictated by Tauri's command macro (State + by-value args).
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn report_drained(
    state: tauri::State<'_, AppState>,
    id: String,
    bytes: usize,
) -> Result<(), String> {
    let engine = state
        .sessions
        .lock()
        .get(&SessionId(id))
        .map(|session| std::sync::Arc::clone(&session.engine))
        .ok_or_else(|| "session not found".to_string())?;
    tauri::async_runtime::spawn_blocking(move || engine.report_drained(bytes))
        .await
        .map_err(|e| e.to_string())
}

/// Begin streaming a session's live status and Claude Code transcript.
///
/// Status comes from Claude Code hook events (reliable for interactive
/// sessions), which Kriyon records to `~/.claude/kriyon/events/<session_id>.jsonl`
/// keyed by Kriyon's own launch id. This tails that exact file: each hook event
/// updates the session's status, and the `transcript_path` the hook reports is
/// tailed through `on_event`. Nothing renders those transcript events (ADR
/// 0019); they feed token/cost usage totals, the sidebar's unseen-output badges
/// (via the frontend's append counter), the Needs-you snippet, and the
/// follow-up session's handoff prompt. The same
/// stream also surfaces the session title (`ai-title`) and Claude's own session
/// id (for `claude --resume`), each emitted as a Tauri event (see ADR 0003).
///
/// # Errors
/// Returns an error string if `HOME` cannot be resolved or the watcher cannot
/// be established.
// Signature is dictated by Tauri's command macro (State + by-value args); the
// body is a flat wiring of one watch's many per-signal callbacks.
#[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
// `(async)` because the activity seed inside `spawn_session_watch` replays the
// tail of the events file (up to `SEED_TAIL_MAX_BYTES`, parsing every line)
// inline on the command path. A non-async command runs on the main thread, and
// every restored session re-subscribes at launch — so that read stacked up on
// the run loop N times over, which is exactly the shape of a slow start. The
// sibling *status* seed was already moved onto its own thread for this reason;
// this one was left behind on the command path.
#[tauri::command(async)]
pub fn watch_transcript(
    app: tauri::AppHandle,
    session_id: String,
    on_event: tauri::ipc::Channel<kriyon_core::transcript::StudioEvent>,
) -> Result<(), String> {
    use tauri::Manager as _;

    let home = app
        .path()
        .home_dir()
        .map_err(|e| e.to_string())
        .or_else(|_| {
            std::env::var("HOME")
                .map_err(|_| "cannot resolve HOME".to_string())
                .map(Into::into)
        })?;
    // The id names on-disk paths (events/usage files, and the watch's tail
    // seed) — the IPC boundary rule: validate before any path interpolation.
    if !kriyon_core::daemon::is_valid_session_id(&session_id) {
        return Err("invalid session id".to_string());
    }

    start_watch(&app, &home, SessionId(session_id), move |event| {
        let _ = on_event.send(event);
    })
}

/// Watch session `id` (its hook events, transcript, usage and activity),
/// whether a window shows it or not: status, the Needs-you list and its
/// push wakes, the saved [Claude session id] and the readable view all come
/// from this. `on_transcript` takes the transcript's events (a window's
/// channel, or nothing). A watch started again replaces the one before.
///
/// # Errors
/// When the watch can't be set up.
pub(crate) fn start_watch<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    home: &std::path::Path,
    id: SessionId,
    on_transcript: impl Fn(kriyon_core::transcript::StudioEvent) + Send + 'static,
) -> Result<(), String> {
    use tauri::Manager as _;
    let events_dir = crate::hooks::events_dir(home);
    let usage_dir = crate::hooks::usage_dir(home);
    let tasks_dir = crate::hooks::tasks_dir(home);

    // Register a runtime so the session shows an Idle dot immediately, before
    // the first hook fires.
    let state = app.state::<AppState>();
    session_registry::ensure_runtime(&state, &id);

    // One sink for every WatchSignal the watch produces: the named
    // [Watch route] (see `watch_route.rs`, where the routing table is unit
    // tested under the mock runtime). A cloned `app` and id ride into the
    // closure; the originals stay for the spawn, registration, and seed below.
    let cb_id = id.clone();
    let cb_app = app.clone();
    let on_signal = move |signal: crate::watcher::WatchSignal| {
        crate::watch_route::route(&cb_app, &cb_id, &on_transcript, signal);
    };

    let dirs = crate::watcher::WatchDirs {
        events: &events_dir,
        usage: &usage_dir,
        tasks: &tasks_dir,
    };
    // What this session's process tree is running right now, for the watch's
    // [Background shell] retraction. The cached table is the right one here:
    // this decides only whether to warn, never what to signal (ADR 0022).
    let sweep_id = id.0.clone();
    let live_shells = Box::new(move || {
        crate::status_rt::process_table().map(|survey| {
            let tree = survey.tree();
            tree.tree_pids(&sweep_id)
                .into_iter()
                .filter_map(|pid| tree.row(pid).map(|row| row.cmd.clone()))
                .collect::<Vec<_>>()
        })
    });

    if let Some(watcher) = crate::watcher::spawn_session_watch(&dirs, &id, live_shells, on_signal)?
    {
        state.watchers.lock().insert(id.clone(), watcher);
    }

    // The watch above tails from EOF, so on its own a (re)subscribed session
    // sits Idle until the next live hook — after an app restart a genuinely
    // blocked session would be missing from the menu-bar badge, and a missed
    // `Stop` could wedge a phantom Waiting onto it. Seed status + ask from the
    // events file's tail so the tracker reflects the recorded history. Runs
    // after the spawn so the overlap window is double-folded (idempotent)
    // rather than lost; if a live event already drove the tracker, the seed
    // yields to it. On its own thread: the read + replay must not stack up on
    // the command path when every session re-subscribes at once on launch.
    let seed_app = app.clone();
    let events_path = crate::hooks::events_file(home, &id.0);
    let usage_path = crate::hooks::usage_file(home, &id.0);
    std::thread::spawn(move || {
        crate::status_rt::seed_from_history(&seed_app, &id, &events_path, &usage_path);
        // Same per-attach hook: restore a [Sleeping session] Kriyon stopped
        // before the app (or just the webview) restarted, so its moon and
        // wake-on-focus come back instead of the row looking awake. Runs after
        // the status seed and reads its own gate (the process table), so the two
        // are independent.
        crate::sleep_rt::reconcile_persisted_sleep(&seed_app, &id.0);
    });
    Ok(())
}

/// Compute the canonical sibling worktree path for `branch` under `repo_path`.
///
/// # Errors
/// Infallible today; returns `Result` for command-signature uniformity.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn worktree_path(repo_path: String, branch: String) -> Result<String, String> {
    Ok(kriyon_core::bootstrap::worktree_path_for(
        &repo_path, &branch,
    ))
}

/// Bootstrap a freshly-created worktree: copy `.env*`, install deps, run the
/// project's optional setup command. Best-effort — a non-`ok` report is returned
/// (not an `Err`) so the caller can offer "Open anyway". Runs on a blocking
/// thread since installs (e.g. `pnpm install`) can take minutes and must not
/// occupy a Tokio worker. Only for a linked worktree of a saved project's
/// folder (ADR-0058), checked on that thread too since it runs git; a refused
/// pair is reported as a failed step that ran nothing.
///
/// # Errors
/// Returns `Err` only if the blocking task itself fails to join (e.g. panics);
/// the bootstrap steps are otherwise always reported via `BootstrapReport`.
#[tauri::command]
pub async fn bootstrap_worktree(
    app: tauri::AppHandle,
    repo_path: String,
    worktree_path: String,
    setup_cmd: Option<String>,
) -> Result<BootstrapReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager as _;
        // A refusal is a failed setup, not an `Err`: the worktree exists by
        // now, and an `Err` reads as "nothing was made" to the caller.
        if let Err(refusal) = crate::folder_cmd::check_worktree_setup(
            &app.state::<StoreState>(),
            &repo_path,
            &worktree_path,
        ) {
            return BootstrapReport::refused(&refusal);
        }
        run_bootstrap(
            &repo_path,
            &worktree_path,
            setup_cmd.as_deref(),
            crate::shell_path::user_path(),
        )
    })
    .await
    .map_err(|e| e.to_string())
}

/// Resolve HOME via Tauri, mirroring `write_seed_prompt`.
pub(crate) fn resolve_home(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    use tauri::Manager as _;
    app.path()
        .home_dir()
        .ok()
        .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
        .ok_or_else(|| "cannot resolve HOME".to_string())
}

/// Record which session the user is currently focused on (or `None` when the
/// window is blurred / nothing is active). Drives OS-notification suppression
/// for the focused session, and marks the focused session's finished output as
/// seen — dropping it from the menu-bar count (see
/// [`kriyon_core::runtime::SessionRuntime::mark_seen`]).
///
/// # Errors
/// Infallible today; returns `Result` for command-signature uniformity.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn set_focused_session(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    id: Option<String>,
) -> Result<(), String> {
    let focused = id.map(SessionId);
    if let Some(session_id) = &focused {
        if let Some(runtime) = state.runtimes.lock().get_mut(session_id) {
            runtime.mark_seen();
        }
    }
    state.focused.lock().clone_from(&focused);
    crate::refresh_needs_you_badge(&app);
    // Focusing a [Sleeping session] wakes it. Best-effort here (the shell may
    // not be at its prompt for a beat); the sleep pass retries while the
    // session stays focused, so a failed first attempt self-heals.
    if let Some(session_id) = &focused {
        if state.sleep.lock().is_sleeping(&session_id.0) {
            crate::sleep_rt::attempt_wake(&app, &session_id.0);
        }
    }
    Ok(())
}

/// List the folder's past Claude Code sessions, newest first, up to `limit`.
///
/// Resolves `~/.claude/projects/<encoded-cwd>/` (the encoding replaces every
/// non-alphanumeric character with `-`, which also prevents the frontend-
/// supplied `cwd` from traversing outside the projects directory) and scans it.
/// A folder Claude has never run in yields an empty page, not an error.
///
/// The most transcripts one scan may read: each is parsed in full (potentially
/// many MB), and `limit` crosses the IPC trust boundary — an unclamped value
/// would let a buggy frontend demand an unbounded disk/memory pass.
const PAST_SESSIONS_LIMIT_MAX: usize = 200;

/// Async with the scan on a blocking thread: it reads and parses up to `limit`
/// whole transcripts (potentially many MB), which must never stall the main
/// thread — a click on "History" has to paint its loading state immediately.
///
/// # Errors
/// Returns an error string if `HOME` cannot be resolved, the existing history
/// directory cannot be read, or the blocking task fails to join.
#[tauri::command]
pub async fn list_past_sessions(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    cwd: String,
    limit: usize,
) -> Result<kriyon_core::history::PastSessionPage, String> {
    use tauri::Manager as _;

    let limit = limit.min(PAST_SESSIONS_LIMIT_MAX);

    let home = app
        .path()
        .home_dir()
        .map_err(|e| e.to_string())
        .or_else(|_| {
            std::env::var("HOME")
                .map_err(|_| "cannot resolve HOME".to_string())
                .map(Into::into)
        })?;
    let dir =
        crate::hooks::projects_dir(&home).join(kriyon_core::history::encode_project_dir(&cwd));
    let cache = state.history_cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut cache = cache.lock();
        kriyon_core::history::list_past_sessions_in_dir_cached(&dir, limit, &mut cache)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Resolve the user's home directory as an absolute path string.
///
/// Used by the frontend to give the default "Home" session a concrete cwd so
/// the pty and the transcript watcher resolve the same real path.
///
/// # Errors
/// Returns an error string if the home directory cannot be resolved.
// Signature is dictated by Tauri's command macro (by-value AppHandle).
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn home_dir(app: tauri::AppHandle) -> Result<String, String> {
    use tauri::Manager as _;

    let home = app
        .path()
        .home_dir()
        .map_err(|e| e.to_string())
        .or_else(|_| {
            std::env::var("HOME")
                .map_err(|_| "cannot resolve HOME".to_string())
                .map(Into::into)
        })?;
    Ok(home.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    mod launch {
        use kriyon_core::uds::UnixStream;
        use std::io::Read as _;
        use std::time::{Duration, Instant};

        use kriyon_core::wire::{Frame, FrameDecoder};
        use tauri::Manager as _;

        use super::super::{launch_claude_in, LaunchOutcome};
        use crate::{AppState, Session, SessionId};

        /// A mock app with session "s" registered over a socket pair; the
        /// daemon's end, to read what is typed.
        fn app_with_session(
            reattached: bool,
        ) -> (tauri::App<tauri::test::MockRuntime>, UnixStream) {
            let app = tauri::test::mock_app();
            app.manage(AppState::default());
            let (daemon, client) = UnixStream::pair().expect("pair");
            let engine = crate::daemon_client::DaemonClient::adopt(client, SessionId("s".into()))
                .expect("client");
            app.state::<AppState>().sessions.lock().insert(
                SessionId("s".into()),
                Session::new(std::sync::Arc::new(engine), None, reattached),
            );
            (app, daemon)
        }

        /// What the daemon was asked to type, within a second.
        fn typed(daemon: &mut UnixStream) -> Vec<u8> {
            daemon
                .set_read_timeout(Some(Duration::from_millis(100)))
                .expect("timeout");
            let mut decoder = FrameDecoder::new();
            let mut out = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut buf = [0u8; 4096];
            while Instant::now() < deadline {
                match daemon.read(&mut buf) {
                    Ok(n) => decoder.push(&buf[..n]),
                    // Quiet after something came: that was all of it.
                    Err(_) if !out.is_empty() => break,
                    Err(_) => {}
                }
                while let Ok(Some(frame)) = decoder.next_frame() {
                    if let Frame::Stdin(bytes) = frame {
                        out.extend(bytes);
                    }
                }
            }
            out
        }

        fn launch(
            app: &tauri::App<tauri::test::MockRuntime>,
            claude_id: Option<&str>,
        ) -> LaunchOutcome {
            launch_claude_in(
                app.handle(),
                &app.state::<AppState>(),
                &SessionId("s".into()),
                claude_id.map(str::to_string),
                None,
                None,
            )
        }

        #[test]
        fn claude_is_launched_into_a_shell_once() {
            let (app, mut daemon) = app_with_session(false);
            assert_eq!(
                launch(&app, None),
                LaunchOutcome::Launched { resuming: false }
            );
            assert_eq!(launch(&app, None), LaunchOutcome::Skipped);
            assert_eq!(typed(&mut daemon), b"claude\r");
        }

        #[test]
        fn a_known_conversation_is_resumed() {
            let (app, mut daemon) = app_with_session(false);
            assert_eq!(
                launch(&app, Some("claude-abc")),
                LaunchOutcome::Launched { resuming: true }
            );
            assert_eq!(typed(&mut daemon), b"claude --resume claude-abc\r");
        }

        #[test]
        fn a_shell_that_outlived_the_app_is_never_launched_into() {
            let (app, mut daemon) = app_with_session(true);
            assert_eq!(launch(&app, None), LaunchOutcome::Reattached);
            assert_eq!(launch(&app, None), LaunchOutcome::Skipped);
            assert_eq!(typed(&mut daemon), b"");
        }

        // A write to a socket whose other end is gone fails at once on Unix;
        // Windows' AF_UNIX can take it into its buffer first.
        #[cfg(unix)]
        #[test]
        fn a_launch_that_never_reached_the_shell_can_be_tried_again() {
            let (app, daemon) = app_with_session(false);
            drop(daemon);
            assert_eq!(launch(&app, None), LaunchOutcome::WriteFailed);
            assert_eq!(
                launch(&app, None),
                LaunchOutcome::WriteFailed,
                "tried again, not skipped as launched"
            );
        }

        #[test]
        fn a_report_address_from_the_webview_reads_with_its_split_off() {
            let report: super::super::ReportArg = serde_json::from_value(serde_json::json!({
                "to": "lead", "from": "child", "splitOff": true
            }))
            .expect("reads");
            assert!(report.split_off);
            let plain: super::super::ReportArg =
                serde_json::from_value(serde_json::json!({ "to": "lead", "from": "child" }))
                    .expect("reads");
            assert!(!plain.split_off);
        }

        #[test]
        fn an_unknown_session_launches_nothing() {
            let app = tauri::test::mock_app();
            app.manage(AppState::default());
            assert_eq!(launch(&app, None), LaunchOutcome::Skipped);
        }
    }

    #[test]
    fn the_daemon_runs_from_its_own_copy_and_old_copies_go() {
        let app = tempfile::tempdir().expect("app dir");
        let run = tempfile::tempdir().expect("run dir");
        let source = app.path().join(PTYD_NAME);
        std::fs::write(&source, b"daemon v1").expect("write");

        let first = staged_ptyd(&source, run.path()).expect("staged");
        assert_ne!(first, source, "never the install folder's own file");
        assert_eq!(std::fs::read(&first).expect("read"), b"daemon v1");
        assert_eq!(
            staged_ptyd(&source, run.path()).expect("staged"),
            first,
            "the same build reuses its copy"
        );

        // An update replaces the daemon beside the app.
        std::fs::write(&source, b"daemon v2, longer").expect("write");
        let second = staged_ptyd(&source, run.path()).expect("staged");
        assert_ne!(second, first);
        assert_eq!(std::fs::read(&second).expect("read"), b"daemon v2, longer");
        assert!(!first.exists(), "an unused older copy is removed");
    }

    #[test]
    fn seed_prompt_path_is_contained_and_typed() {
        let run = tempfile::tempdir().expect("run dir");
        // A valid id yields <run>/<id>.prompt.
        let path = seed_prompt_path(run.path(), "abc-123").expect("valid id");
        assert_eq!(
            path.file_name().unwrap().to_str().unwrap(),
            "abc-123.prompt"
        );
        assert!(path.starts_with(run.path()), "stays inside the run dir");
        // A traversal id is rejected (same guard as the session socket).
        assert!(seed_prompt_path(run.path(), "../evil").is_none());
        assert!(seed_prompt_path(run.path(), "a/b").is_none());
    }

    fn store_with_project(path: &Path) -> StoreState {
        let store = crate::store::Store::open_in_memory().unwrap();
        store
            .upsert_project(&crate::store::ProjectRow {
                id: "p1".into(),
                name: "proj".into(),
                path: path.to_string_lossy().into_owned(),
                color: None,
                setup_command: None,
                pinned_at: None,
                folder_id: None,
            })
            .unwrap();
        StoreState(parking_lot::Mutex::new(store))
    }

    #[test]
    fn a_session_starts_in_a_folder_inside_a_project_as_given() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("sub")).unwrap();
        let store = store_with_project(project.path());
        let given = project.path().join("sub").to_string_lossy().into_owned();
        // The shell starts in the spelling the session was saved with: Claude
        // keys its transcripts by that folder, so resuming depends on it.
        assert_eq!(
            session_cwd(&store, &given, Path::new("/nowhere")).unwrap(),
            given
        );
    }

    #[test]
    fn an_empty_cwd_means_home_and_home_must_be_approved_too() {
        let home = tempfile::tempdir().unwrap();
        let home_str = home.path().to_string_lossy().into_owned();
        assert_eq!(
            session_cwd(&store_with_project(home.path()), "", home.path()).unwrap(),
            home_str
        );
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            session_cwd(&store_with_project(other.path()), "", home.path()).unwrap_err(),
            "cwd is not a known session or project root"
        );
    }

    #[test]
    fn a_session_in_an_unapproved_folder_is_refused() {
        let project = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let err = session_cwd(
            &store_with_project(project.path()),
            &elsewhere.path().to_string_lossy(),
            Path::new("/nowhere"),
        )
        .unwrap_err();
        assert_eq!(err, "cwd is not a known session or project root");
    }
}
