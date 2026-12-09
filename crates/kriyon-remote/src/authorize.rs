//! The host's one check (spec §8): every message from a [Remote device]
//! passes [`authorize`] before anything acts on it, and the PTY-writer task
//! repeats the input checks with [`recheck_at_write`], atomically with the
//! write, so a takeover, removal or new dialog in between still wins.
//!
//! Pure: the host resolves what needs IO first and hands in the result —
//! the project folder's check (`kriyon_core::folder::check_folder`) as
//! [`ProjectFolder`], the CLI dialog as [`Dialog`].

use kriyon_core::session::check_screen_size;

use crate::codec::Decoded;
use crate::control::Control;
use crate::message::{EndpointId, Epoch, FromDevice, RefuseReason, Role};

/// What [`authorize`] decided.
pub type Verdict = Result<(), RefuseReason>;

/// The most cells (columns × rows) a session's screen may have to be viewed
/// remotely, so its worst snapshot fits [`crate::compress::MAX_SNAPSHOT`].
pub const MAX_REMOTE_CELLS: u32 = 250_000;

/// The narrowest a remote device may make a session (spec §7).
pub const MIN_REMOTE_COLS: u16 = 80;

/// The longest title a remote start may give, in bytes.
pub const MAX_TITLE: usize = 200;

/// The longest sealed push token the host keeps.
pub const MAX_SEALED_PUSH_TOKEN: usize = 2 * 1024;

/// A [Device sign-in] user code a device may ask its host to approve: 4 to
/// 16 ASCII letters, digits or dashes (`BisBig`'s are 8 letters and digits).
/// It is shown to the person and sent to the API, so nothing else passes.
#[must_use]
pub fn sign_in_code_ok(code: &str) -> bool {
    (4..=16).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The stream a message arrived on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream<'a> {
    /// The connection's first stream: hello, control, starts, push tokens.
    Control,
    /// A session stream whose `Open` hasn't arrived yet.
    Unopened,
    /// A session stream, opened on this session.
    Session(&'a str),
}

/// A project's folder, as the host found it before calling [`authorize`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectFolder {
    /// The project exists and its folder is inside an approved root.
    Approved,
    /// The project exists, but its folder isn't inside an approved root.
    NotAllowed,
    NoSuchProject,
}

/// The longest project id (its folder's path) a start may name.
pub const MAX_PROJECT_ID: usize = 4096;

/// A start's arguments, checked on the device before they are sent, by the
/// same rules the host's check holds the title to: a project id is a short,
/// one-line path; a title is short plain text (no characters that hide,
/// join or reorder text).
///
/// # Errors
/// [`RefuseReason::OutOfRange`] for either.
pub fn check_start_request(project_id: &str, title: Option<&str>) -> Result<(), RefuseReason> {
    check_path_spelling(project_id)?;
    if let Some(title) = title {
        crate::text::check_shown_text(title, MAX_TITLE)?;
    }
    Ok(())
}

/// A project id or a folder path from a device: not empty, at most
/// [`MAX_PROJECT_ID`] bytes, one line (no control characters). Whether it
/// names a folder the device may have is the host's to check on its disk.
///
/// # Errors
/// [`RefuseReason::OutOfRange`].
pub fn check_path_spelling(path: &str) -> Result<(), RefuseReason> {
    if path.is_empty() || path.len() > MAX_PROJECT_ID || path.chars().any(char::is_control) {
        return Err(RefuseReason::OutOfRange);
    }
    Ok(())
}

/// What a person reads when [`check_start_request`] refuses a start.
#[must_use]
pub fn start_request_words(project_id: &str, title: Option<&str>) -> Option<&'static str> {
    check_start_request(project_id, title).err()?;
    Some(if check_start_request(project_id, None).is_err() {
        "That isn't a project that computer listed."
    } else {
        "Keep the title to one short line of plain text."
    })
}

impl ProjectFolder {
    /// Whether a session may start in it, or why not.
    ///
    /// # Errors
    /// [`RefuseReason::FolderNotAllowed`] or [`RefuseReason::NoSuchProject`].
    pub fn allows(self) -> Result<(), RefuseReason> {
        match self {
            Self::Approved => Ok(()),
            Self::NotAllowed => Err(RefuseReason::FolderNotAllowed),
            Self::NoSuchProject => Err(RefuseReason::NoSuchProject),
        }
    }
}

/// The CLI dialog of a session, as the host's dialog watch sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dialog {
    /// A dialog shows now.
    pub showing: bool,
    /// The screen `seq` at which a dialog last appeared or changed; `None`
    /// when none has this run.
    pub changed_at_seq: Option<u64>,
}

/// What the check needs to know about one session.
#[derive(Clone, Copy, Debug)]
pub struct SessionView<'a> {
    /// The current [Session run].
    pub run: u64,
    pub control: &'a Control,
    pub dialog: Dialog,
    /// Claude Code's [Input box] holds text someone typed, as the daemon
    /// last said (`kriyon_core::input_box`); `false` from a daemon that
    /// doesn't say.
    pub input_typed: bool,
    /// The host's screen size now.
    pub cols: u16,
    pub rows: u16,
}

/// Whether a `cols` × `rows` screen is small enough to view remotely.
fn viewable(cols: u16, rows: u16) -> bool {
    u32::from(cols) * u32::from(rows) <= MAX_REMOTE_CELLS
}

/// What the host knows, looked up as the check needs it.
pub trait HostFacts {
    /// The role of `device` if it is paired.
    fn role(&self, device: &EndpointId) -> Option<Role>;
    fn session(&self, id: &str) -> Option<SessionView<'_>>;
    fn project_folder(&self, project_id: &str) -> ProjectFolder;
    /// The oldest protocol minor the host accepts.
    fn min_protocol_minor(&self) -> u16;
}

/// The checks a write to the PTY needs, taken from `Input`, `Compose` or
/// `Resize` so the writer task can run them again at the moment it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingWrite {
    pub run: u64,
    pub epoch: Epoch,
    /// `None` for a resize or a compose, which answer no dialog.
    pub seen_seq: Option<u64>,
    /// `Compose`, which is refused while a dialog shows.
    pub compose: bool,
    /// The first key of a `Compose`: refused while someone has typed in
    /// Claude Code's [Input box], so a whole message never lands in the
    /// middle of theirs. The keys after it are the message's own.
    pub starts_message: bool,
}

impl PendingWrite {
    /// The same write, for a `Compose`'s keys after its first.
    #[must_use]
    pub fn rest_of_message(&self) -> Self {
        Self {
            starts_message: false,
            ..*self
        }
    }

    /// The write `message` asks for, if it is one.
    #[must_use]
    pub fn of(message: &FromDevice) -> Option<Self> {
        match *message {
            FromDevice::Input {
                run,
                epoch,
                seen_seq,
                ..
            } => Some(Self {
                run,
                epoch,
                seen_seq: Some(seen_seq),
                compose: false,
                starts_message: false,
            }),
            // It answers no dialog (refused while one shows), so what the
            // device saw of the screen doesn't matter.
            FromDevice::Compose { run, epoch, .. } => Some(Self {
                run,
                epoch,
                seen_seq: None,
                compose: true,
                starts_message: true,
            }),
            FromDevice::Resize { run, epoch, .. } => Some(Self {
                run,
                epoch,
                seen_seq: None,
                compose: false,
                starts_message: false,
            }),
            _ => None,
        }
    }
}

/// Whether session `id` may be shown, its screen too when `screen`: read
/// for its entries only, a screen of any size will do.
fn may_show(host: &impl HostFacts, id: &str, screen: bool) -> Result<(), RefuseReason> {
    let session = host.session(id).ok_or(RefuseReason::NoSuchSession)?;
    if !screen || viewable(session.cols, session.rows) {
        Ok(())
    } else {
        Err(RefuseReason::ScreenTooLarge)
    }
}

/// Decide whether `device` may have `message`, which arrived on `stream`.
///
/// # Errors
/// The [`RefuseReason`] to answer with `Refused`.
pub fn authorize(
    device: &EndpointId,
    stream: Stream<'_>,
    message: &Decoded<FromDevice>,
    host: &impl HostFacts,
) -> Verdict {
    // Paired first, whatever the message: a removed device must learn it was
    // removed, so it stops retrying.
    let role = host.role(device).ok_or(RefuseReason::NotPaired)?;
    let Decoded::Message(message) = message else {
        return Err(RefuseReason::UnknownMessage);
    };
    let controller = || {
        if role == Role::Controller {
            Ok(())
        } else {
            Err(RefuseReason::NotAllowed)
        }
    };
    let session_exists = |id: &str| {
        host.session(id)
            .map(|_| ())
            .ok_or(RefuseReason::NoSuchSession)
    };
    match (message, stream) {
        (FromDevice::Hello { protocol_minor, .. }, Stream::Control) => {
            let min_minor = host.min_protocol_minor();
            if *protocol_minor < min_minor {
                return Err(RefuseReason::TooOld { min_minor });
            }
            Ok(())
        }
        (FromDevice::Open { session_id, screen }, Stream::Unopened) => {
            may_show(host, session_id, *screen)
        }
        (FromDevice::Screen { on }, Stream::Session(id)) => may_show(host, id, *on),
        (
            FromDevice::Resync
            | FromDevice::RequestEntries { .. }
            | FromDevice::StopEntries
            | FromDevice::OlderEntries { .. }
            | FromDevice::RequestHistory { .. }
            | FromDevice::RequestNewestHistory { .. },
            Stream::Session(id),
        ) => session_exists(id),
        // Nothing to take since ADR-0063: kept on the wire, it changes
        // nothing a write depends on.
        (FromDevice::TakeControl { session_id }, Stream::Control) => {
            controller()?;
            session_exists(session_id)
        }
        (
            FromDevice::Input { .. } | FromDevice::Compose { .. } | FromDevice::Resize { .. },
            Stream::Session(id),
        ) => {
            // Always a write in this arm; refusing otherwise fails closed.
            let Some(write) = PendingWrite::of(message) else {
                return Err(RefuseReason::NotAllowed);
            };
            recheck_at_write(device, id, &write, host)?;
            if let FromDevice::Resize { cols, rows, .. } = *message {
                if cols < MIN_REMOTE_COLS
                    || check_screen_size(cols, rows).is_err()
                    || !viewable(cols, rows)
                {
                    return Err(RefuseReason::OutOfRange);
                }
            }
            Ok(())
        }
        (
            FromDevice::StartSession {
                project_id,
                title,
                worktree,
                ..
            },
            Stream::Control,
        ) => {
            controller()?;
            if let Some(title) = title {
                crate::text::check_shown_text(title, MAX_TITLE)?;
            }
            // Worktree setup runs scripts, so a remote start never asks for it.
            if *worktree {
                return Err(RefuseReason::NotAllowed);
            }
            host.project_folder(project_id).allows()
        }
        // The codec already refuses a PushToken message over 2 KiB; this is
        // the same bound on the token itself, so the check doesn't rely on it.
        (FromDevice::PushToken { sealed, .. }, Stream::Control) => {
            if sealed.len() > MAX_SEALED_PUSH_TOKEN {
                return Err(RefuseReason::OutOfRange);
            }
            Ok(())
        }
        // Signing a device in to the host's relay account is the person's
        // own say on the host; a Viewer never asks it (ADR-0067).
        (FromDevice::RelaySignInAsk { user_code }, Stream::Control) => {
            controller()?;
            if !sign_in_code_ok(user_code) {
                return Err(RefuseReason::OutOfRange);
            }
            Ok(())
        }
        // [Folder browsing] (ADR-0068): a Controller may already reach every
        // folder under home from a terminal.
        (FromDevice::ListFolders { .. } | FromDevice::AddProject { .. }, Stream::Control) => {
            controller()?;
            check_folder_message(message)
        }
        // Giving back control, or alerts going off, takes nothing: any
        // paired device's own, even one it doesn't hold.
        (FromDevice::ReleaseControl { .. } | FromDevice::ForgetPushToken, Stream::Control) => {
            Ok(())
        }
        // A known message on a stream it doesn't belong to.
        _ => Err(RefuseReason::NotAllowed),
    }
}

/// The spelling of a [Folder browsing] request's message, by
/// [`check_folder_request`]. Anything else fails closed.
fn check_folder_message(message: &FromDevice) -> Verdict {
    match message {
        FromDevice::ListFolders { path, .. } => check_folder_request(path.as_deref(), None),
        FromDevice::AddProject {
            path, new_folder, ..
        } => check_folder_request(Some(path), new_folder.as_deref()),
        _ => Err(RefuseReason::NotAllowed),
    }
}

/// A [Folder browsing] request's arguments, checked on the device before
/// they are sent, by the rules the host's check holds them to: a path is a
/// short one-line path ([`check_path_spelling`]); a new folder's name is one
/// plain part (`kriyon_core::folder_browse::new_folder_name_ok`). The host
/// checks the path on its disk against the home folder before it lists or
/// saves anything.
///
/// # Errors
/// [`RefuseReason::OutOfRange`] for either.
pub fn check_folder_request(path: Option<&str>, new_folder: Option<&str>) -> Verdict {
    path.map_or(Ok(()), check_path_spelling)?;
    match new_folder {
        Some(name) if !kriyon_core::folder_browse::new_folder_name_ok(name) => {
            Err(RefuseReason::OutOfRange)
        }
        _ => Ok(()),
    }
}

/// What a person reads when [`check_folder_request`] refuses a request.
#[must_use]
pub fn folder_request_words(path: Option<&str>, new_folder: Option<&str>) -> Option<&'static str> {
    check_folder_request(path, new_folder).err()?;
    Some(if check_folder_request(path, None).is_err() {
        "That isn't a folder that computer listed."
    } else {
        "A folder's name is one plain name: no slashes, and not starting with a dot."
    })
}

/// Run the write checks again inside the PTY-writer task, atomically with
/// the write: paired, role, session, run and dialog. Who typed last and the
/// epoch are not checked (ADR-0063): every Controller types straight in.
///
/// # Errors
/// The [`RefuseReason`] the write is refused for; nothing is written.
pub fn recheck_at_write(
    device: &EndpointId,
    session_id: &str,
    write: &PendingWrite,
    host: &impl HostFacts,
) -> Verdict {
    if host.role(device).ok_or(RefuseReason::NotPaired)? != Role::Controller {
        return Err(RefuseReason::NotAllowed);
    }
    let session = host
        .session(session_id)
        .ok_or(RefuseReason::NoSuchSession)?;
    if write.run != session.run {
        return Err(RefuseReason::Stale);
    }
    // A dialog that appeared or changed after the device's last drawn update:
    // it would be answering something it never saw.
    let missed_dialog = write
        .seen_seq
        .zip(session.dialog.changed_at_seq)
        .is_some_and(|(seen, changed)| seen < changed);
    if missed_dialog {
        return Err(RefuseReason::Stale);
    }
    if write.compose && session.dialog.showing {
        return Err(RefuseReason::DialogOpen);
    }
    // Someone is halfway through a message of their own in Claude's input
    // box: a whole message from a device would land in it (ADR-0063's note).
    if write.starts_message && session.input_typed {
        return Err(RefuseReason::InputBoxInUse);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Instant;

    use kriyon_core::session::MAX_SCREEN_SIDE;

    use super::*;

    const PHONE: EndpointId = [1; 32];
    const VIEWER: EndpointId = [2; 32];
    const STRANGER: EndpointId = [9; 32];
    const RUN: u64 = 77;
    const S: &str = "s1";

    struct Host {
        devices: HashMap<EndpointId, Role>,
        control: Control,
        dialog: Dialog,
        input_typed: bool,
        session_exists: bool,
        folder: ProjectFolder,
        screen: (u16, u16),
    }

    impl HostFacts for Host {
        fn role(&self, device: &EndpointId) -> Option<Role> {
            self.devices.get(device).copied()
        }
        fn session(&self, id: &str) -> Option<SessionView<'_>> {
            (self.session_exists && id == S).then_some(SessionView {
                run: RUN,
                control: &self.control,
                dialog: self.dialog,
                input_typed: self.input_typed,
                cols: self.screen.0,
                rows: self.screen.1,
            })
        }
        fn project_folder(&self, _project_id: &str) -> ProjectFolder {
            self.folder
        }
        fn min_protocol_minor(&self) -> u16 {
            2
        }
    }

    /// A host where PHONE (a Controller) typed last in session S.
    fn host() -> (Host, Instant) {
        let now = Instant::now();
        let mut control = Control::new(5);
        control.device_typed(PHONE);
        let host = Host {
            devices: HashMap::from([(PHONE, Role::Controller), (VIEWER, Role::Viewer)]),
            control,
            dialog: Dialog::default(),
            input_typed: false,
            session_exists: true,
            folder: ProjectFolder::Approved,
            screen: (120, 40),
        };
        (host, now)
    }

    fn check(host: &Host, device: EndpointId, stream: Stream<'_>, message: FromDevice) -> Verdict {
        authorize(&device, stream, &Decoded::Message(message), host)
    }

    fn hello(minor: u16) -> FromDevice {
        FromDevice::Hello {
            app_version: "1".into(),
            protocol_minor: minor,
        }
    }

    fn input(host: &Host, seen_seq: u64) -> FromDevice {
        FromDevice::Input {
            run: RUN,
            epoch: host.control.epoch(),
            seen_seq,
            bytes: b"y".to_vec(),
            write_id: 0,
        }
    }

    fn compose(host: &Host) -> FromDevice {
        FromDevice::Compose {
            run: RUN,
            epoch: host.control.epoch(),
            text: "hi".into(),
            write_id: 0,
        }
    }

    fn resize(host: &Host, cols: u16, rows: u16) -> FromDevice {
        FromDevice::Resize {
            run: RUN,
            epoch: host.control.epoch(),
            cols,
            rows,
            write_id: 0,
        }
    }

    fn start(worktree: bool) -> FromDevice {
        FromDevice::StartSession {
            request_id: [3; 16],
            project_id: "p".into(),
            title: None,
            worktree,
        }
    }

    fn take() -> FromDevice {
        FromDevice::TakeControl {
            session_id: S.into(),
        }
    }

    const SESSION: Stream<'static> = Stream::Session(S);

    // Row: Hello, Resync, Open, RequestEntries — paired, session exists.

    #[test]
    fn an_unpaired_device_is_refused_whatever_it_sends() {
        let (h, _) = host();
        for (stream, message) in [
            (Stream::Control, hello(2)),
            (
                Stream::Unopened,
                FromDevice::Open {
                    session_id: S.into(),
                    screen: true,
                },
            ),
            (SESSION, FromDevice::Resync),
            (SESSION, input(&h, 0)),
            (
                Stream::Control,
                FromDevice::PushToken {
                    key_id: 1,
                    sealed: vec![],
                },
            ),
        ] {
            assert_eq!(
                check(&h, STRANGER, stream, message),
                Err(RefuseReason::NotPaired)
            );
        }
    }

    #[test]
    fn an_unpaired_device_is_told_so_even_for_an_unknown_message() {
        let (h, _) = host();
        let unknown = Decoded::Unknown { tag: 99 };
        assert_eq!(
            authorize(&STRANGER, Stream::Control, &unknown, &h),
            Err(RefuseReason::NotPaired)
        );
    }

    #[test]
    fn a_viewer_may_say_hello_open_resync_and_ask_for_entries() {
        let (h, _) = host();
        assert_eq!(check(&h, VIEWER, Stream::Control, hello(2)), Ok(()));
        let open = FromDevice::Open {
            session_id: S.into(),
            screen: true,
        };
        assert_eq!(check(&h, VIEWER, Stream::Unopened, open), Ok(()));
        assert_eq!(check(&h, VIEWER, SESSION, FromDevice::Resync), Ok(()));
        assert_eq!(
            check(&h, VIEWER, SESSION, FromDevice::RequestEntries { since: 0 }),
            Ok(())
        );
        assert_eq!(check(&h, VIEWER, SESSION, FromDevice::StopEntries), Ok(()));
        let older = || FromDevice::OlderEntries {
            request: 1,
            below: 1,
            cursor: String::new(),
        };
        assert_eq!(check(&h, VIEWER, SESSION, older()), Ok(()));
        let history = || FromDevice::RequestHistory { request: 1 };
        assert_eq!(check(&h, VIEWER, SESSION, history()), Ok(()));
        let newest = || FromDevice::RequestNewestHistory { request: 1 };
        assert_eq!(check(&h, VIEWER, SESSION, newest()), Ok(()));
        assert_eq!(
            check(&h, VIEWER, Stream::Control, newest()),
            Err(RefuseReason::NotAllowed)
        );
        assert_eq!(
            check(&h, VIEWER, Stream::Control, history()),
            Err(RefuseReason::NotAllowed)
        );
        assert_eq!(
            check(&h, VIEWER, Stream::Control, older()),
            Err(RefuseReason::NotAllowed),
            "a session stream's"
        );
        assert_eq!(
            check(&h, VIEWER, Stream::Control, FromDevice::StopEntries),
            Err(RefuseReason::NotAllowed),
            "a session stream's"
        );
    }

    #[test]
    fn opening_or_resyncing_a_session_that_is_gone_is_refused() {
        let (mut h, _) = host();
        h.session_exists = false;
        let open = FromDevice::Open {
            session_id: S.into(),
            screen: true,
        };
        assert_eq!(
            check(&h, VIEWER, Stream::Unopened, open),
            Err(RefuseReason::NoSuchSession)
        );
        for message in [FromDevice::Resync, FromDevice::RequestEntries { since: 0 }] {
            assert_eq!(
                check(&h, VIEWER, SESSION, message),
                Err(RefuseReason::NoSuchSession)
            );
        }
    }

    #[test]
    fn a_host_screen_too_big_to_send_cannot_be_opened() {
        let (mut h, _) = host();
        let open = || FromDevice::Open {
            session_id: S.into(),
            screen: true,
        };
        h.screen = (500, 500);
        assert_eq!(check(&h, VIEWER, Stream::Unopened, open()), Ok(()));
        h.screen = (501, 500);
        assert_eq!(
            check(&h, VIEWER, Stream::Unopened, open()),
            Err(RefuseReason::ScreenTooLarge)
        );
        // Its entries can still be read; its screen can't be turned on.
        let entries_only = FromDevice::Open {
            session_id: S.into(),
            screen: false,
        };
        assert_eq!(check(&h, VIEWER, Stream::Unopened, entries_only), Ok(()));
        assert_eq!(
            check(&h, VIEWER, SESSION, FromDevice::Screen { on: true }),
            Err(RefuseReason::ScreenTooLarge)
        );
        assert_eq!(
            check(&h, VIEWER, SESSION, FromDevice::Screen { on: false }),
            Ok(())
        );
        assert_eq!(
            check(
                &h,
                VIEWER,
                Stream::Control,
                FromDevice::Screen { on: false }
            ),
            Err(RefuseReason::NotAllowed)
        );
    }

    #[test]
    fn a_device_may_not_resize_past_what_it_may_view() {
        let (h, _) = host();
        assert_eq!(check(&h, PHONE, SESSION, resize(&h, 500, 500)), Ok(()));
        assert_eq!(
            check(&h, PHONE, SESSION, resize(&h, 600, 500)),
            Err(RefuseReason::OutOfRange)
        );
    }

    #[test]
    fn a_device_on_an_older_protocol_minor_is_told_the_minimum() {
        let (h, _) = host();
        assert_eq!(
            check(&h, PHONE, Stream::Control, hello(1)),
            Err(RefuseReason::TooOld { min_minor: 2 })
        );
    }

    #[test]
    fn a_message_on_the_wrong_stream_is_refused() {
        let (h, _) = host();
        let open = || FromDevice::Open {
            session_id: S.into(),
            screen: true,
        };
        for (stream, message) in [
            (SESSION, hello(2)),
            (Stream::Control, open()),
            (SESSION, open()),
            (Stream::Control, FromDevice::Resync),
            (Stream::Unopened, FromDevice::Resync),
            (Stream::Control, input(&h, 0)),
            (SESSION, take()),
            (SESSION, start(false)),
            (
                SESSION,
                FromDevice::PushToken {
                    key_id: 1,
                    sealed: vec![],
                },
            ),
        ] {
            assert_eq!(
                check(&h, PHONE, stream, message.clone()),
                Err(RefuseReason::NotAllowed),
                "{message:?} on {stream:?}"
            );
        }
    }

    // Row: TakeControl — role, control rules.

    #[test]
    fn any_paired_device_may_give_back_control_and_forget_its_push_token() {
        let (h, _) = host();
        let give_back = || FromDevice::ReleaseControl {
            session_id: S.into(),
        };
        for device in [VIEWER, PHONE] {
            // Giving back what it doesn't hold changes nothing.
            assert_eq!(check(&h, device, Stream::Control, give_back()), Ok(()));
            assert_eq!(
                check(&h, device, Stream::Control, FromDevice::ForgetPushToken),
                Ok(())
            );
        }
        assert_eq!(
            check(&h, STRANGER, Stream::Control, give_back()),
            Err(RefuseReason::NotPaired)
        );
        assert_eq!(
            check(&h, PHONE, SESSION, give_back()),
            Err(RefuseReason::NotAllowed),
            "only on the control stream"
        );
    }

    // Row: RelaySignInAsk — role, the code's shape (ADR-0067).

    #[test]
    fn only_a_controller_may_ask_its_host_to_sign_it_in() {
        let (h, _) = host();
        let ask = |code: &str| FromDevice::RelaySignInAsk {
            user_code: code.into(),
        };
        assert_eq!(check(&h, PHONE, Stream::Control, ask("ABCD1234")), Ok(()));
        assert_eq!(
            check(&h, VIEWER, Stream::Control, ask("ABCD1234")),
            Err(RefuseReason::NotAllowed)
        );
        assert_eq!(
            check(&h, STRANGER, Stream::Control, ask("ABCD1234")),
            Err(RefuseReason::NotPaired)
        );
        assert_eq!(
            check(&h, PHONE, SESSION, ask("ABCD1234")),
            Err(RefuseReason::NotAllowed),
            "only on the control stream"
        );
        let long = "A".repeat(17);
        for bad in [
            "",
            "ABC",
            "ABCD 1234",
            "ABCD\u{1b}234",
            "ÄBCD1234",
            long.as_str(),
        ] {
            assert_eq!(
                check(&h, PHONE, Stream::Control, ask(bad)),
                Err(RefuseReason::OutOfRange),
                "{bad:?}"
            );
        }
        assert_eq!(check(&h, PHONE, Stream::Control, ask("ABCD-1234")), Ok(()));
    }

    // Row: ListFolders and AddProject — role, stream, spelling (ADR-0068).
    // The disk check (`check_folder` against the home folder) is the host's.

    fn list(path: Option<&str>) -> FromDevice {
        FromDevice::ListFolders {
            request: 1,
            path: path.map(str::to_string),
        }
    }

    fn add(path: &str, new_folder: Option<&str>) -> FromDevice {
        FromDevice::AddProject {
            request: 1,
            path: path.into(),
            new_folder: new_folder.map(str::to_string),
        }
    }

    #[test]
    fn only_a_controller_may_browse_folders_or_add_a_project() {
        let (h, _) = host();
        for message in [list(None), list(Some("/Users/me")), add("/Users/me", None)] {
            assert_eq!(check(&h, PHONE, Stream::Control, message.clone()), Ok(()));
            assert_eq!(
                check(&h, VIEWER, Stream::Control, message.clone()),
                Err(RefuseReason::NotAllowed),
                "{message:?}"
            );
            assert_eq!(
                check(&h, STRANGER, Stream::Control, message.clone()),
                Err(RefuseReason::NotPaired)
            );
            assert_eq!(
                check(&h, PHONE, SESSION, message.clone()),
                Err(RefuseReason::NotAllowed),
                "only on the control stream"
            );
        }
    }

    #[test]
    fn a_folder_path_is_a_short_one_line_path() {
        let (h, _) = host();
        let long = "/".to_string() + &"a".repeat(MAX_PROJECT_ID);
        for bad in ["", "/Users/me\n/x", long.as_str()] {
            assert_eq!(
                check(&h, PHONE, Stream::Control, list(Some(bad))),
                Err(RefuseReason::OutOfRange),
                "{bad:?}"
            );
            assert_eq!(
                check(&h, PHONE, Stream::Control, add(bad, None)),
                Err(RefuseReason::OutOfRange),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_new_folder_is_one_plain_name() {
        let (h, _) = host();
        assert_eq!(
            check(&h, PHONE, Stream::Control, add("/Users/me", Some("app"))),
            Ok(())
        );
        let long = "x".repeat(256);
        for bad in ["", ".", "..", ".git", "a/b", "a\\b", "a\tb", long.as_str()] {
            assert_eq!(
                check(&h, PHONE, Stream::Control, add("/Users/me", Some(bad))),
                Err(RefuseReason::OutOfRange),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_viewer_may_not_take_control() {
        let (h, _) = host();
        assert_eq!(
            check(&h, VIEWER, Stream::Control, take()),
            Err(RefuseReason::NotAllowed)
        );
    }

    /// ADR-0063: nothing to take, so nothing waits for the host.
    #[test]
    fn take_control_is_allowed_even_right_after_the_host_typed() {
        let (mut h, now) = host();
        h.control.host_typed(now);
        assert_eq!(check(&h, PHONE, Stream::Control, take()), Ok(()));
    }

    #[test]
    fn control_of_a_session_that_is_gone_is_refused() {
        let (mut h, _) = host();
        h.session_exists = false;
        assert_eq!(
            check(&h, PHONE, Stream::Control, take()),
            Err(RefuseReason::NoSuchSession)
        );
    }

    // Row: Input, Resize — role, run + seen_seq, size (ADR-0063: no holder
    // or epoch check).

    #[test]
    fn input_on_the_current_run_is_allowed() {
        let (h, _) = host();
        assert_eq!(check(&h, PHONE, SESSION, input(&h, 0)), Ok(()));
        assert_eq!(check(&h, PHONE, SESSION, resize(&h, 80, 24)), Ok(()));
    }

    #[test]
    fn a_viewer_may_not_type_resize_or_compose() {
        let (h, _) = host();
        for message in [input(&h, 0), resize(&h, 80, 24), compose(&h)] {
            assert_eq!(
                check(&h, VIEWER, SESSION, message),
                Err(RefuseReason::NotAllowed)
            );
        }
    }

    /// ADR-0063: every Controller types straight in, whoever typed last and
    /// whatever epoch it saw.
    #[test]
    fn a_controller_types_whoever_typed_last_and_whatever_its_epoch() {
        let (mut h, now) = host();
        let seen = input(&h, 0);
        h.control.host_typed(now);
        h.control.device_typed([7; 32]);
        assert_eq!(check(&h, PHONE, SESSION, seen), Ok(()));
    }

    #[test]
    fn input_for_an_old_run_is_stale() {
        let (h, _) = host();
        let old_run = FromDevice::Input {
            run: RUN - 1,
            epoch: h.control.epoch(),
            seen_seq: 0,
            bytes: vec![],
            write_id: 0,
        };
        assert_eq!(check(&h, PHONE, SESSION, old_run), Err(RefuseReason::Stale));
    }

    #[test]
    fn input_sent_before_the_device_saw_a_new_dialog_is_stale() {
        let (mut h, _) = host();
        h.dialog = Dialog {
            showing: true,
            changed_at_seq: Some(40),
        };
        assert_eq!(
            check(&h, PHONE, SESSION, input(&h, 39)),
            Err(RefuseReason::Stale)
        );
        assert_eq!(check(&h, PHONE, SESSION, input(&h, 40)), Ok(()));
    }

    #[test]
    fn a_size_outside_the_bounds_is_out_of_range() {
        let (h, _) = host();
        let too_big = MAX_SCREEN_SIDE + 1;
        for (cols, rows) in [(79, 24), (80, 0), (too_big, 24), (80, too_big)] {
            assert_eq!(
                check(&h, PHONE, SESSION, resize(&h, cols, rows)),
                Err(RefuseReason::OutOfRange),
                "{cols}x{rows}"
            );
        }
        assert_eq!(
            check(&h, PHONE, SESSION, resize(&h, MAX_SCREEN_SIDE, 250)),
            Ok(())
        );
    }

    // Row: Compose — as Input, plus no dialog showing.

    #[test]
    fn compose_while_a_dialog_shows_is_refused_but_input_is_not() {
        let (mut h, _) = host();
        h.dialog = Dialog {
            showing: true,
            changed_at_seq: Some(5),
        };
        assert_eq!(
            check(&h, PHONE, SESSION, compose(&h)),
            Err(RefuseReason::DialogOpen)
        );
        assert_eq!(check(&h, PHONE, SESSION, input(&h, 10)), Ok(()));
        h.dialog.showing = false;
        assert_eq!(check(&h, PHONE, SESSION, compose(&h)), Ok(()));
    }

    /// A compose answers no dialog: it is refused while one shows, checked
    /// again at the write. So it needs no screen seen, and a device reading
    /// entries with its screen off can write one.
    #[test]
    fn compose_needs_no_screen_seen_but_input_does() {
        let (mut h, _) = host();
        h.dialog = Dialog {
            showing: false,
            changed_at_seq: Some(50),
        };
        assert_eq!(check(&h, PHONE, SESSION, compose(&h)), Ok(()));
        assert_eq!(
            check(&h, PHONE, SESSION, input(&h, 10)),
            Err(RefuseReason::Stale)
        );
        // Its run and epoch still count.
        let old_run = FromDevice::Compose {
            run: RUN + 1,
            epoch: h.control.epoch(),
            text: "hi".into(),
            write_id: 0,
        };
        assert_eq!(check(&h, PHONE, SESSION, old_run), Err(RefuseReason::Stale));
    }

    #[test]
    fn a_start_is_checked_on_the_device_as_the_host_checks_it() {
        assert_eq!(check_start_request("/work/app", Some("Fix login")), Ok(()));
        assert_eq!(check_start_request("/work/app", None), Ok(()));
        for (project, title) in [
            ("", None),
            ("/work/\napp", None),
            ("/work/app", Some("two\nlines")),
            // A family emoji is joined with zero-width joiners: the host
            // refuses those in titles, so the device does too.
            ("/work/app", Some("Fix \u{1F468}\u{200D}\u{1F469} bug")),
        ] {
            assert_eq!(
                check_start_request(project, title),
                Err(RefuseReason::OutOfRange),
                "{project:?} {title:?}"
            );
        }
        assert!(check_start_request(&"x".repeat(MAX_PROJECT_ID + 1), None).is_err());
        assert_eq!(start_request_words("/work/app", Some("ok")), None);
        assert_eq!(
            start_request_words("/work/app", Some("a\nb")),
            Some("Keep the title to one short line of plain text.")
        );
        assert_eq!(
            start_request_words("", None),
            Some("That isn't a project that computer listed.")
        );
        assert!(check_start_request("/work/app", Some(&"t".repeat(MAX_TITLE + 1))).is_err());
    }

    // Row: StartSession — role; project exists, folder approved.

    #[test]
    fn a_session_starts_only_in_an_approved_project_folder() {
        let (mut h, _) = host();
        assert_eq!(check(&h, PHONE, Stream::Control, start(false)), Ok(()));
        h.folder = ProjectFolder::NotAllowed;
        assert_eq!(
            check(&h, PHONE, Stream::Control, start(false)),
            Err(RefuseReason::FolderNotAllowed)
        );
        h.folder = ProjectFolder::NoSuchProject;
        assert_eq!(
            check(&h, PHONE, Stream::Control, start(false)),
            Err(RefuseReason::NoSuchProject)
        );
    }

    #[test]
    fn a_start_title_must_be_short_plain_text() {
        let (h, _) = host();
        let titled = |title: &str| FromDevice::StartSession {
            request_id: [3; 16],
            project_id: "p".into(),
            title: Some(title.into()),
            worktree: false,
        };
        assert_eq!(
            check(&h, PHONE, Stream::Control, titled("Fix the login bug")),
            Ok(())
        );
        for bad in [
            "",
            "x\u{1b}]0;evil\u{7}",
            "two\nlines",
            &"a".repeat(MAX_TITLE + 1),
        ] {
            assert_eq!(
                check(&h, PHONE, Stream::Control, titled(bad)),
                Err(RefuseReason::OutOfRange),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_viewer_may_not_start_a_session() {
        let (h, _) = host();
        assert_eq!(
            check(&h, VIEWER, Stream::Control, start(false)),
            Err(RefuseReason::NotAllowed)
        );
    }

    #[test]
    fn a_remote_start_may_not_set_up_a_worktree() {
        let (h, _) = host();
        assert_eq!(
            check(&h, PHONE, Stream::Control, start(true)),
            Err(RefuseReason::NotAllowed)
        );
    }

    // Row: PushToken — size.

    #[test]
    fn any_paired_device_may_send_a_push_token_of_a_sane_size() {
        let (h, _) = host();
        let token = |len| FromDevice::PushToken {
            key_id: 1,
            sealed: vec![0; len],
        };
        assert_eq!(
            check(&h, VIEWER, Stream::Control, token(MAX_SEALED_PUSH_TOKEN)),
            Ok(())
        );
        assert_eq!(
            check(
                &h,
                VIEWER,
                Stream::Control,
                token(MAX_SEALED_PUSH_TOKEN + 1)
            ),
            Err(RefuseReason::OutOfRange)
        );
    }

    // Row: anything else.

    #[test]
    fn an_unknown_message_is_refused_as_unknown() {
        let (h, _) = host();
        let unknown = Decoded::Unknown { tag: 99 };
        assert_eq!(
            authorize(&PHONE, Stream::Control, &unknown, &h),
            Err(RefuseReason::UnknownMessage)
        );
    }

    // At the write: the same checks, against the state at that moment.

    /// ADR-0063: the host typing between the check and the write takes
    /// nothing: the write goes in; a removal still wins.
    #[test]
    fn the_host_typing_between_the_check_and_the_write_takes_nothing() {
        let (mut h, now) = host();
        let message = input(&h, 0);
        assert_eq!(check(&h, PHONE, SESSION, message.clone()), Ok(()));
        let write = PendingWrite::of(&message).expect("a write");
        h.control.host_typed(now);
        assert_eq!(recheck_at_write(&PHONE, S, &write, &h), Ok(()));
        h.devices.remove(&PHONE);
        assert_eq!(
            recheck_at_write(&PHONE, S, &write, &h),
            Err(RefuseReason::NotPaired)
        );
    }

    #[test]
    fn a_dialog_that_appears_before_the_write_wins() {
        let (mut h, _) = host();
        let write = PendingWrite::of(&input(&h, 3)).expect("a write");
        assert_eq!(recheck_at_write(&PHONE, S, &write, &h), Ok(()));
        h.dialog = Dialog {
            showing: true,
            changed_at_seq: Some(4),
        };
        assert_eq!(
            recheck_at_write(&PHONE, S, &write, &h),
            Err(RefuseReason::Stale)
        );
        let compose = PendingWrite::of(&compose(&h)).expect("a write");
        assert_eq!(
            recheck_at_write(&PHONE, S, &compose, &h),
            Err(RefuseReason::DialogOpen)
        );
    }

    #[test]
    fn a_message_waits_while_someone_has_typed_in_claudes_input_box() {
        let (mut h, _) = host();
        h.input_typed = true;
        let message = PendingWrite::of(&compose(&h)).expect("a write");
        assert_eq!(
            recheck_at_write(&PHONE, S, &message, &h),
            Err(RefuseReason::InputBoxInUse)
        );
        // The message's own keys after its first: its text is in the box now.
        let rest = message.rest_of_message();
        assert_eq!(recheck_at_write(&PHONE, S, &rest, &h), Ok(()));
        // Plain typing is the person's own: it goes in, as at a keyboard.
        let typing = PendingWrite::of(&input(&h, 0)).expect("a write");
        assert_eq!(recheck_at_write(&PHONE, S, &typing, &h), Ok(()));
        h.input_typed = false;
        assert_eq!(recheck_at_write(&PHONE, S, &message, &h), Ok(()));
    }

    #[test]
    fn a_device_removed_before_the_write_is_refused() {
        let (mut h, _) = host();
        let write = PendingWrite::of(&input(&h, 0)).expect("a write");
        h.devices.remove(&PHONE);
        assert_eq!(
            recheck_at_write(&PHONE, S, &write, &h),
            Err(RefuseReason::NotPaired)
        );
    }

    #[test]
    fn only_input_compose_and_resize_are_writes() {
        let (h, _) = host();
        assert!(PendingWrite::of(&input(&h, 0)).is_some());
        assert!(PendingWrite::of(&compose(&h)).is_some_and(|w| w.compose));
        assert!(PendingWrite::of(&resize(&h, 80, 24)).is_some_and(|w| w.seen_seq.is_none()));
        assert_eq!(PendingWrite::of(&FromDevice::Resync), None);
    }
}
