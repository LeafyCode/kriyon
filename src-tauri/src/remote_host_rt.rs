//! The app as [`kriyon_remote_link::host_runtime`] sees it: its sessions, their gates, and
//! whether a remote device looks on.

use kriyon_core::cli_dialog::dialog_showing;
use kriyon_core::session::SessionId;
use kriyon_remote::authorize::{Dialog, PendingWrite};
use kriyon_remote::message::{EndpointId, RefuseReason, Role, SessionInfo};
use tauri::Manager as _;

use crate::{AppState, StoreState};
use kriyon_core::daemon::DaemonEvent;
use kriyon_remote_link::host_runtime::{DaemonAsk, LiveSession, Serve, ServeHost};

/// How many times a snapshot ask is tried, [`ASK_RETRY`] apart.
const ASK_TRIES: u32 = 40;
const ASK_RETRY: std::time::Duration = std::time::Duration::from_millis(50);

/// Session `id` served while its start is under way: unless [`Self::keep`]
/// is called, dropping it stops serving it, so a failed start leaves nothing
/// registered.
pub struct Attached<R: tauri::Runtime = tauri::Wry> {
    app: tauri::AppHandle<R>,
    id: SessionId,
    kept: bool,
}

impl<R: tauri::Runtime> Attached<R> {
    /// The start succeeded: keep serving it.
    pub fn keep(mut self) {
        self.kept = true;
    }
}

impl<R: tauri::Runtime> Drop for Attached<R> {
    fn drop(&mut self) {
        if !self.kept {
            detach(&self.app, &self.id);
        }
    }
}

/// A newly registered client for session `id`: tell it a remote device
/// looks on, if one has the session open (a wake or a reattach while a
/// device watches).
pub fn note_engine(
    app: &tauri::AppHandle,
    id: &SessionId,
    engine: &crate::daemon_client::DaemonClient,
) {
    if app
        .try_state::<Serve>()
        .is_some_and(|serve| serve.is_onlooked(&id.0))
    {
        engine.set_remote_onlooker(true);
    }
}

/// Serve session `id` to remote devices, before its daemon client is built:
/// the daemon names its run in its first frame. Snapshot requests go out on
/// the blocking pool, so the daemon reader that makes them never takes the
/// sessions lock (a close can hold it while joining that reader).
#[must_use = "dropping it stops serving the session"]
pub fn attach<R: tauri::Runtime>(app: &tauri::AppHandle<R>, id: &SessionId) -> Attached<R> {
    let attached = Attached {
        app: app.clone(),
        id: id.clone(),
        kept: false,
    };
    let Some(serve) = app.try_state::<Serve>() else {
        return attached;
    };
    let ask_app = app.clone();
    let ask_id = id.clone();
    let size_app = app.clone();
    let size_id = id.clone();
    serve.attach(
        &id.0,
        move |ask| {
            let app = ask_app.clone();
            let id = ask_id.clone();
            tauri::async_runtime::spawn_blocking(move || {
                // A new run's ask can come before its client is registered;
                // asked again for a moment rather than lost, which would
                // leave the device waiting for an answer nobody makes.
                for _ in 0..ASK_TRIES {
                    let engine = app
                        .state::<AppState>()
                        .sessions
                        .lock()
                        .get(&id)
                        .map(|session| std::sync::Arc::clone(&session.engine));
                    let asked = engine.is_some_and(|engine| {
                        match ask {
                            DaemonAsk::Snapshot(requester) => engine.request_snapshot(requester),
                            DaemonAsk::History(requester) => engine.request_history(requester),
                        }
                        .is_ok()
                    });
                    if asked {
                        return;
                    }
                    std::thread::sleep(ASK_RETRY);
                }
            });
        },
        move || {
            size_app
                .state::<AppState>()
                .writers
                .facts(&size_id)
                .map_or(crate::session_writer::DEFAULT_SCREEN, |facts| facts.size)
        },
    );
    attached
}

/// One event from session `id`'s daemon, for remote devices and the
/// session's gate: its run, and where a dialog changed.
pub fn on_event<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    id: &SessionId,
    event: DaemonEvent<'_>,
) {
    let Some(serve) = app.try_state::<Serve>() else {
        return;
    };
    let note = serve.on_event(&id.0, event);
    let state = app.state::<AppState>();
    if let Some(run) = note.run {
        state.writers.set_run(id, run);
    }
    if let Some(typed) = note.input_box {
        state.writers.set_input_box(id, typed);
    }
    if let Some((dialog, at)) = note.dialog {
        let ask = state
            .runtimes
            .lock()
            .get(id)
            .and_then(|runtime| runtime.ask().cloned());
        state.writers.set_dialog(
            id,
            Dialog {
                showing: dialog_showing(dialog.open, ask.as_ref()),
                changed_at_seq: Some(at),
            },
        );
    }
}

/// Stop serving session `id`: it closed.
pub fn detach<R: tauri::Runtime>(app: &tauri::AppHandle<R>, id: &SessionId) {
    if let Some(serve) = app.try_state::<Serve>() {
        serve.detach(&id.0);
    }
}

/// `device`'s role now, as [`ServeHost::role_now`] answers it. Its own
/// function, for any runtime, so a remote start asks the same with or
/// without a window (a test has none).
pub(crate) fn role_now<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    device: &EndpointId,
    connected: Role,
) -> Option<Role> {
    app.state::<AppState>()
        .writers
        .role_now(device, Some(connected))
}

/// The folder of project `project_id`, as [`ServeHost::project_folder`]
/// answers it, for any runtime.
pub(crate) fn project_folder<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    project_id: &str,
) -> kriyon_remote::authorize::ProjectFolder {
    use kriyon_remote::authorize::ProjectFolder;
    match crate::folder_cmd::project_folder(&app.state::<StoreState>(), project_id) {
        Ok(crate::folder_cmd::ProjectFolderCheck::Approved(_)) => ProjectFolder::Approved,
        Ok(crate::folder_cmd::ProjectFolderCheck::NotAllowed(_)) => ProjectFolder::NotAllowed,
        // A store that can't be read approves nothing.
        Ok(crate::folder_cmd::ProjectFolderCheck::NoSuchProject) | Err(_) => {
            ProjectFolder::NoSuchProject
        }
    }
}

/// What `device`'s start `request_id` was answered, as
/// [`ServeHost::started`] answers it, for any runtime.
pub(crate) fn started<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    device: &EndpointId,
    request_id: &[u8; 16],
) -> Option<Result<String, RefuseReason>> {
    crate::remote_starts::answered(
        &app.state::<StoreState>().0.lock(),
        device,
        request_id,
        kriyon_remote_link::host_runtime::now_ms(),
    )
}

/// [`ServeHost`] over the running app.
pub struct AppServeHost(pub tauri::AppHandle);

impl AppServeHost {
    /// Session `id`'s daemon client, cloned out from under the sessions lock.
    fn engine(&self, id: &SessionId) -> Option<std::sync::Arc<crate::daemon_client::DaemonClient>> {
        self.0
            .state::<AppState>()
            .sessions
            .lock()
            .get(id)
            .map(|session| std::sync::Arc::clone(&session.engine))
    }

    /// The home folder, and `path` (the home folder for `None`) checked
    /// against it alone: [Folder browsing]'s one root (ADR-0068).
    fn browsed(
        &self,
        path: Option<&str>,
    ) -> Result<(std::path::PathBuf, kriyon_core::folder::CheckedFolder), RefuseReason> {
        let home =
            crate::commands::resolve_home(&self.0).map_err(|_| RefuseReason::FolderNotAllowed)?;
        let path = match path {
            Some(path) => path.to_string(),
            None => home.to_string_lossy().into_owned(),
        };
        let folder = kriyon_core::folder::check_folder(&path, std::slice::from_ref(&home))
            .map_err(|_| RefuseReason::FolderNotAllowed)?;
        Ok((home, folder))
    }
}

impl ServeHost for AppServeHost {
    fn audit(&self, event: kriyon_remote::audit::AuditEvent) {
        crate::remote_audit::record(&self.0, &event);
    }

    fn host_name(&self) -> String {
        kriyon_core::host::computer_name()
    }

    fn sessions(&self) -> Vec<SessionInfo> {
        let state = self.0.state::<AppState>();
        let store = self.0.state::<StoreState>();
        let home = crate::commands::resolve_home(&self.0).ok();
        crate::session_list_rt::current(&state, &store, home.as_deref())
            .map(|list| list.into_iter().map(SessionInfo::from).collect())
            .unwrap_or_default()
    }

    fn usage(&self) -> kriyon_remote::message::PlanUsage {
        // As the desktop shows it: off with "Live usage" off.
        let limits = self.0.state::<AppState>().plan_limits.lock().last();
        kriyon_remote::message::PlanUsage::from(&limits)
    }

    fn session(&self, id: &str) -> Option<LiveSession> {
        let facts = self
            .0
            .state::<AppState>()
            .writers
            .facts(&SessionId(id.to_string()))?;
        Some(LiveSession {
            run: facts.run,
            control: facts.control,
            dialog: facts.dialog,
            size: facts.size,
        })
    }

    fn device_input(
        &self,
        id: &str,
        device: &EndpointId,
        role: Role,
        write: &PendingWrite,
        bytes: &[u8],
    ) -> Result<bool, RefuseReason> {
        let id = SessionId(id.to_string());
        let engine = self.engine(&id).ok_or(RefuseReason::NoSuchSession)?;
        self.0.state::<AppState>().writers.device_input(
            &id,
            engine.as_ref(),
            device,
            Some(role),
            write,
            bytes,
        )
    }

    fn device_resize(
        &self,
        id: &str,
        device: &EndpointId,
        role: Role,
        write: &PendingWrite,
        size: (u16, u16),
    ) -> Result<bool, RefuseReason> {
        let id = SessionId(id.to_string());
        let engine = self.engine(&id).ok_or(RefuseReason::NoSuchSession)?;
        self.0.state::<AppState>().writers.device_resize(
            &id,
            engine.as_ref(),
            device,
            Some(role),
            write,
            size,
        )
    }

    fn entries(
        &self,
        id: &str,
        stamp: Option<u64>,
    ) -> kriyon_remote_link::host_runtime::EntriesBuilt {
        crate::readable_rt::entries(&self.0, id, stamp)
    }

    fn role_now(&self, device: &EndpointId, connected: Role) -> Option<Role> {
        role_now(&self.0, device, connected)
    }

    fn release(&self, device: &EndpointId) {
        let state = self.0.state::<AppState>();
        let engines = crate::session_registry::live_engines(&state);
        // The writers tell every device (their change hook).
        let _ = state.writers.release_device(device, &engines);
    }

    fn give_back(&self, id: &str, device: &EndpointId) {
        let state = self.0.state::<AppState>();
        let engines: Vec<_> = crate::session_registry::live_engines(&state)
            .into_iter()
            .filter(|(session, _)| session.0 == id)
            .collect();
        // As a release, for this one session; the writers tell every device.
        let _ = state.writers.release_device(device, &engines);
    }

    fn projects(&self) -> Vec<kriyon_remote::message::ProjectInfo> {
        let store = self.0.state::<StoreState>();
        let (projects, sessions) = {
            let store = store.0.lock();
            (
                store.list_projects().unwrap_or_default(),
                store.list_sessions().unwrap_or_default(),
            )
        };
        // Parked as the desktop's sidebar decides: every open session parked.
        let parked = kriyon_core::orphan::fully_parked_projects(
            sessions
                .iter()
                .filter(|session| session.archived_at.is_none())
                .map(|session| (session.project_id.as_str(), session.parked_at.is_some())),
        );
        projects
            .into_iter()
            // Only where a remote start would be allowed.
            .filter(|project| {
                self.project_folder(&project.id)
                    == kriyon_remote::authorize::ProjectFolder::Approved
            })
            .map(|project| kriyon_remote::message::ProjectInfo {
                parked: parked.contains(&project.id),
                id: project.id,
                name: project.name,
            })
            .collect()
    }

    fn project_folder(&self, project_id: &str) -> kriyon_remote::authorize::ProjectFolder {
        project_folder(&self.0, project_id)
    }

    fn started(
        &self,
        device: &EndpointId,
        request_id: &[u8; 16],
    ) -> Option<Result<String, RefuseReason>> {
        started(&self.0, device, request_id)
    }

    fn start_session(
        &self,
        device: EndpointId,
        start: kriyon_remote_link::host_runtime::RemoteStart,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, RefuseReason>> + Send>>
    {
        Box::pin(crate::session_start::start_remote(
            self.0.clone(),
            device,
            start,
        ))
    }

    fn set_push_token(&self, device: &EndpointId, key_id: u32, sealed: Vec<u8>) {
        // A token that couldn't be kept is given again on the next connect;
        // until then this computer can't wake that device, so say why.
        if let Err(why) = self
            .0
            .state::<StoreState>()
            .0
            .lock()
            .set_push_token(device, key_id, &sealed)
        {
            eprintln!("kriyon: a device's push token couldn't be kept: {why}");
        }
    }

    fn relay_sign_in_ask(
        &self,
        device: &EndpointId,
        user_code: String,
        answer: kriyon_remote_link::host_runtime::SignInReply,
    ) {
        crate::relay_cmd::sign_in_asked(&self.0, *device, user_code, answer);
    }

    fn forget_push_token(&self, device: &EndpointId) {
        // One that couldn't be deleted goes when the device is removed.
        let _ = self
            .0
            .state::<StoreState>()
            .0
            .lock()
            .forget_push_token(device);
    }

    fn list_folders(
        &self,
        path: Option<&str>,
    ) -> Result<kriyon_remote_link::host_runtime::FolderListing, RefuseReason> {
        use kriyon_core::folder_browse::{list_folders, MAX_LISTED_FOLDERS};
        let (home, folder) = self.browsed(path)?;
        let (found, more) = list_folders(&folder, &home, MAX_LISTED_FOLDERS)
            .map_err(|_| RefuseReason::FolderNotAllowed)?;
        let projects: Vec<std::path::PathBuf> =
            crate::store_cmd::project_folders(&self.0.state::<StoreState>())
                .into_iter()
                .map(|(_, path)| path)
                .collect();
        let folders = found
            .into_iter()
            .map(|entry| kriyon_remote::message::FolderInfo {
                is_project: projects.contains(&folder.canonical().join(&entry.name)),
                is_git: entry.is_git,
                name: entry.name,
            })
            .collect();
        Ok(kriyon_remote_link::host_runtime::FolderListing {
            path: folder.canonical().to_string_lossy().into_owned(),
            folders,
            more,
        })
    }

    fn add_project(&self, path: &str, new_folder: Option<&str>) -> Result<String, RefuseReason> {
        use tauri::Emitter as _;
        let (home, parent) = self.browsed(Some(path))?;
        let folder = match new_folder {
            Some(name) => kriyon_core::folder_browse::make_folder(&parent, name, &home)
                .map_err(|_| RefuseReason::FolderNotAllowed)?,
            None => parent,
        };
        let (id, added) =
            crate::store_cmd::save_remote_project(&self.0.state::<StoreState>(), &folder).map_err(
                |why| {
                    eprintln!("kriyon: a project a device added couldn't be saved: {why}");
                    RefuseReason::FolderNotAllowed
                },
            )?;
        // The sidebar shows it at once, as a project the desktop added.
        if let Some(row) = added {
            let _ = self.0.emit(crate::store_cmd::PROJECT_ADDED_EVENT, row);
        }
        Ok(id)
    }

    fn set_onlooked(&self, id: &str, onlooked: bool) {
        // Opened while asleep (or stuck): woken, as desktop focus wakes it.
        // The wake decides, and does its typing on its own thread.
        if onlooked {
            crate::sleep_rt::attempt_wake(&self.0, id);
        }
        let engine = self
            .0
            .state::<AppState>()
            .sessions
            .lock()
            .get(&SessionId(id.to_string()))
            .map(|session| std::sync::Arc::clone(&session.engine));
        if let Some(engine) = engine {
            engine.set_remote_onlooker(onlooked);
        }
    }
}
