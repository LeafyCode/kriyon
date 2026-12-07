//! The messages of the remote protocol (spec §4–§9), one enum per direction
//! and ALPN.
//!
//! On the wire a message is its postcard encoding: the variant's position as
//! a varint (the tag), then its fields. So **variants are only ever appended**,
//! never reordered or removed, and fields are only appended at the end of a
//! variant (spec §3). The golden tests below pin every tag.

use kriyon_core::session::SessionStatus;
use kriyon_core::session_digest::SessionDigest;
pub use kriyon_core::session_digest::{Diff, Question};
use kriyon_core::standing::SessionListEntry;
pub use kriyon_core::standing::StandingState;
use serde::{Deserialize, Serialize};

/// A [Session]'s id, as the host names it.
pub type SessionId = String;

/// A [Remote device]'s or [Host]'s iroh endpoint id: its Ed25519 public key.
pub type EndpointId = [u8; 32];

/// Bytes as text, two lowercase hex digits a byte: an endpoint id as 64.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, b| {
            let _ = write!(text, "{b:02x}");
            text
        })
}

/// The endpoint id `text` names: exactly 64 lowercase hex digits, nothing
/// else (it crossed from an app's screens).
#[must_use]
pub fn parse_id_hex(text: &str) -> Option<EndpointId> {
    let lower_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if text.len() != 64 || !text.bytes().all(lower_hex) {
        return None;
    }
    let mut id = [0_u8; 32];
    for (i, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(id)
}

/// A device's id for one `StartSession`, so a resend returns the same session.
pub type RequestId = [u8; 16];

/// What a [Paired device] may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// Sees screens and status; never sends input.
    Viewer,
    /// Can do anything the person can in a terminal.
    Controller,
}

/// The [Typing control] epoch of one session: random per app start, then a
/// counter, so a value never repeats across restarts (spec §7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Epoch {
    pub host_boot_id: u64,
    pub counter: u64,
}

/// Who holds [Typing control] of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Holder {
    /// The person at the host's own keyboard.
    Host,
    /// A remote device, by its endpoint id.
    Device(EndpointId),
}

/// One session as a device sees it: the host's [Session list] entry, field
/// for field, so a device shows the same standing as the desktop (never
/// "Idle" where the desktop says "Unknown").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub title: String,
    pub project_id: String,
    pub status: SessionStatus,
    pub standing: StandingState,
    /// On the Needs-you list.
    pub needs_you: bool,
    /// A CLI dialog shows.
    pub dialog_open: bool,
    /// Unix milliseconds.
    pub last_change_ms: i64,
    /// The rest is its [Session digest], for a device's Home: each `None`
    /// when it doesn't apply now or isn't known. Claude's question while
    /// the dialog shows.
    pub question: Option<Question>,
    /// "<Tool> · <target>", while running.
    pub activity: Option<String>,
    /// When the running turn began (Unix ms).
    pub running_since_ms: Option<i64>,
    /// How the last turn ended, in a line or two.
    pub turn_summary: Option<String>,
    /// What the last turn changed.
    pub diff: Option<Diff>,
    /// When the question showing was asked: tells it from another that
    /// reads the same, so an answer tapped on one never lands on the other.
    /// `None` with no question, or from a host that doesn't say (appended
    /// later: an older host's record reads as `None`).
    pub question_asked_at: Option<String>,
}

impl From<SessionListEntry> for SessionInfo {
    fn from(entry: SessionListEntry) -> Self {
        let SessionListEntry {
            id,
            title,
            project_id,
            status,
            standing,
            needs_you,
            dialog_open,
            last_change_ms,
            digest,
        } = entry;
        let SessionDigest {
            question,
            activity,
            running_since_ms,
            turn_summary,
            diff,
            question_asked_at,
        } = digest;
        Self {
            id,
            // The person's words or Claude's: redacted and cut, as every
            // other text a device is sent.
            title: kriyon_core::readable::cut(
                &kriyon_core::redact::redact(&title),
                crate::authorize::MAX_TITLE,
            ),
            project_id,
            status,
            standing,
            needs_you,
            dialog_open,
            last_change_ms,
            question,
            activity,
            running_since_ms,
            turn_summary,
            diff,
            question_asked_at,
        }
    }
}

/// Why the host refused a message (spec §8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefuseReason {
    NotPaired,
    NoSuchSession,
    /// The device's role may not send this, or it came on the wrong stream.
    NotAllowed,
    /// The device doesn't hold, or can't take, [Typing control].
    NotInControl,
    /// Old run or epoch, or a dialog changed after `seen_seq`.
    Stale,
    /// A size or length outside its bounds.
    OutOfRange,
    /// `Compose` while a CLI dialog shows.
    DialogOpen,
    /// The project's folder isn't inside an approved root.
    FolderNotAllowed,
    UnknownMessage,
    /// The device speaks an older protocol minor than the host accepts.
    TooOld {
        min_minor: u16,
    },
    /// `StartSession` names a project the host doesn't have.
    NoSuchProject,
    /// `Open` of a session whose screen is too big to send.
    ScreenTooLarge,
    /// `StartSession` was allowed, but the session couldn't be started (its
    /// shell didn't open).
    StartFailed,
    /// `Compose` while someone has typed in Claude Code's [Input box] at the
    /// host: the message would land in the middle of theirs. Nothing was
    /// typed; send it again once theirs is sent or cleared.
    InputBoxInUse,
}

/// The protocol minor this side speaks: the host sends it in `Welcome`,
/// a device in `Hello`. 1: updates go streamed
/// ([`crate::compress::STREAMED_UPDATES_MINOR`]). 2: older entries come a
/// page at a time ([`OLDER_ENTRIES_MINOR`]). 3: the newest part of the
/// earlier output alone ([`crate::history::NEWEST_HISTORY_MINOR`]).
pub const PROTOCOL_MINOR: u16 = 3;

/// The host minor from which a device may ask for older [Readable view]
/// entries (`OlderEntries`); an older host keeps its "older in the
/// terminal" note.
pub const OLDER_ENTRIES_MINOR: u16 = 2;

/// The longest cursor an `OlderEntries` names; a longer one is a stale
/// cursor, answered from the window's start again. A cursor is an entry's
/// key (`kriyon_core::readable`: a time, a place, a tool call's id), far
/// shorter.
pub const MAX_OLDER_CURSOR: usize = 512;

/// The oldest protocol minor a host accepts in `Hello`.
pub const MIN_PROTOCOL_MINOR: u16 = 0;

/// The longest an `Input` or `Compose` message may be, tag included (the
/// codec's limit for them; spec §3).
pub const MAX_INPUT_MESSAGE: usize = 64 * 1024;

/// The most typing one `Input` carries: its message's limit less what its
/// other fields can take (five varints of at most 10 bytes, the tag, and the
/// bytes' length).
pub const MAX_INPUT_BYTES: usize = MAX_INPUT_MESSAGE - 64;

/// A project on the host, as a device's project picker shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    /// Every session in it is parked: put away on the host for now.
    pub parked: bool,
}

/// Device to host on `kriyon/remote/1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromDevice {
    /// Control stream, first message.
    Hello {
        app_version: String,
        protocol_minor: u16,
    },
    /// First message on a new session stream. `screen: false` opens it for
    /// [Readable view] entries only: no snapshot or updates until `Screen {
    /// on: true }`; it still counts as an onlooker (spec §6).
    Open { session_id: SessionId, screen: bool },
    /// Session stream: send a fresh snapshot.
    Resync,
    /// Session stream: send [Readable view] entries, and keep sending them
    /// (spec §6). `since`, the highest `seq` the device has: with all it
    /// was sent, only what changed comes, else the window with a reset
    /// (`crate::entries::EntryReader::resume`).
    RequestEntries { since: u64 },
    /// Control stream.
    TakeControl { session_id: SessionId },
    /// Session stream.
    /// `write_id` (the device's, never 0, rising) comes back in the write's
    /// answer, so a device with two writes in flight tells their answers
    /// apart. So for `Compose` and `Resize`.
    Input {
        run: u64,
        epoch: Epoch,
        seen_seq: u64,
        bytes: Vec<u8>,
        write_id: u32,
    },
    /// Session stream.
    Compose {
        run: u64,
        epoch: Epoch,
        text: String,
        write_id: u32,
    },
    /// Session stream.
    Resize {
        run: u64,
        epoch: Epoch,
        cols: u16,
        rows: u16,
        write_id: u32,
    },
    /// Control stream.
    StartSession {
        request_id: RequestId,
        project_id: String,
        title: Option<String>,
        worktree: bool,
    },
    /// Control stream. `key_id` names the push sender's key `sealed` was
    /// sealed to (spec §10), so the sender can rotate keys.
    PushToken { key_id: u32, sealed: Vec<u8> },
    /// Session stream: stop sending [Readable view] entries; the screen
    /// goes on (spec §6).
    StopEntries,
    /// Session stream: send the screen (a snapshot, then updates) or stop
    /// sending it; the stream and its entries go on (spec §6).
    Screen { on: bool },
    /// Control stream: give back [Typing control] of a session this device
    /// holds; the host bumps the epoch, as for any release (spec §5).
    ReleaseControl { session_id: SessionId },
    /// Control stream: this device turned its alerts off; the host deletes
    /// its sealed push token (spec §10).
    ForgetPushToken,
    /// Control stream: sign this device in to our relay with the host's own
    /// account ([Shared sign-in], ADR-0067). `user_code` is the device's own
    /// [Device sign-in] code; the host approves it once the person says yes,
    /// and answers `RelaySignInAnswer`. The device gets its token from its
    /// own poll; no token crosses the link.
    RelaySignInAsk { user_code: String },
    /// Control stream: the folders inside `path`, or inside the home folder
    /// when `None` ([Folder browsing], ADR-0068). Answered `Folders` or
    /// `FolderRefused`, named by the device's `request` number.
    ListFolders { request: u32, path: Option<String> },
    /// Control stream: save the folder `path` as a project, or first make
    /// the one folder `new_folder` inside it and save that (ADR-0068).
    /// Answered `ProjectAdded` (a project already: its id) or
    /// `FolderRefused`.
    AddProject {
        request: u32,
        path: String,
        new_folder: Option<String>,
    },
    /// Session stream, while reading entries (host minor 2): a page of the
    /// [Readable view] entries older than the window (spec §6). `cursor` is
    /// the one the last page came with; empty for the first page, which
    /// starts below the window's entry `below`. Answered `OlderEntries`,
    /// named by the device's `request` number.
    OlderEntries {
        request: u32,
        below: u64,
        cursor: String,
    },
    /// Session stream (host minor 2): the session's [Output history], the
    /// raw output that scrolled past ("Show earlier output", spec §6).
    /// Answered `History` parts, named by the device's `request` number.
    RequestHistory { request: u32 },
    /// Session stream (host minor 3): the newest part of the session's
    /// [Output history] alone (`kriyon_remote::history::NEWEST_HISTORY`).
    /// Answered `HistoryCut` (when older output was left out), then
    /// `History` parts, named by the device's `request` number.
    RequestNewestHistory { request: u32 },
}

/// The kind of a [`FromDevice`] message; its number is the message's tag on
/// the wire (pinned by test), so limits can name kinds, not numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FromDeviceKind {
    Hello = 0,
    Open = 1,
    Resync = 2,
    RequestEntries = 3,
    TakeControl = 4,
    Input = 5,
    Compose = 6,
    Resize = 7,
    StartSession = 8,
    PushToken = 9,
    StopEntries = 10,
    Screen = 11,
    ReleaseControl = 12,
    ForgetPushToken = 13,
    RelaySignInAsk = 14,
    ListFolders = 15,
    AddProject = 16,
    OlderEntries = 17,
    RequestHistory = 18,
    RequestNewestHistory = 19,
}

impl FromDeviceKind {
    const ALL: [Self; 20] = [
        Self::Hello,
        Self::Open,
        Self::Resync,
        Self::RequestEntries,
        Self::TakeControl,
        Self::Input,
        Self::Compose,
        Self::Resize,
        Self::StartSession,
        Self::PushToken,
        Self::StopEntries,
        Self::Screen,
        Self::ReleaseControl,
        Self::ForgetPushToken,
        Self::RelaySignInAsk,
        Self::ListFolders,
        Self::AddProject,
        Self::OlderEntries,
        Self::RequestHistory,
        Self::RequestNewestHistory,
    ];

    /// The kind with wire tag `tag`, if this side knows it.
    #[must_use]
    pub fn from_tag(tag: u32) -> Option<Self> {
        usize::try_from(tag)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }
}

impl FromDevice {
    /// This message's kind.
    #[must_use]
    pub fn kind(&self) -> FromDeviceKind {
        match self {
            Self::Hello { .. } => FromDeviceKind::Hello,
            Self::Open { .. } => FromDeviceKind::Open,
            Self::Resync => FromDeviceKind::Resync,
            Self::RequestEntries { .. } => FromDeviceKind::RequestEntries,
            Self::TakeControl { .. } => FromDeviceKind::TakeControl,
            Self::Input { .. } => FromDeviceKind::Input,
            Self::Compose { .. } => FromDeviceKind::Compose,
            Self::Resize { .. } => FromDeviceKind::Resize,
            Self::StartSession { .. } => FromDeviceKind::StartSession,
            Self::PushToken { .. } => FromDeviceKind::PushToken,
            Self::StopEntries => FromDeviceKind::StopEntries,
            Self::Screen { .. } => FromDeviceKind::Screen,
            Self::ReleaseControl { .. } => FromDeviceKind::ReleaseControl,
            Self::ForgetPushToken => FromDeviceKind::ForgetPushToken,
            Self::RelaySignInAsk { .. } => FromDeviceKind::RelaySignInAsk,
            Self::ListFolders { .. } => FromDeviceKind::ListFolders,
            Self::AddProject { .. } => FromDeviceKind::AddProject,
            Self::OlderEntries { .. } => FromDeviceKind::OlderEntries,
            Self::RequestHistory { .. } => FromDeviceKind::RequestHistory,
            Self::RequestNewestHistory { .. } => FromDeviceKind::RequestNewestHistory,
        }
    }
}

/// Host to device on `kriyon/remote/1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToDevice {
    Welcome {
        host_name: String,
        protocol_minor: u16,
        role: Role,
        #[serde(with = "crate::nested::list")]
        sessions: Vec<SessionInfo>,
    },
    /// `at` is Unix milliseconds.
    Heartbeat {
        seq: u64,
        at: u64,
    },
    SessionList {
        #[serde(with = "crate::nested::list")]
        sessions: Vec<SessionInfo>,
    },
    /// One session's entry changed.
    SessionStatus {
        #[serde(with = "crate::nested::one")]
        session: SessionInfo,
    },
    Control {
        session_id: SessionId,
        holder: Holder,
        epoch: Epoch,
    },
    /// `bytes` is one zstd frame of the [Screen snapshot].
    Snapshot {
        run: u64,
        seq: u64,
        cols: u16,
        rows: u16,
        bytes: Vec<u8>,
        skipped: bool,
    },
    /// One numbered part of a snapshot over 1 MiB compressed. Every part
    /// carries the snapshot's fields; `bytes` joined in `index` order is the
    /// zstd frame.
    SnapshotPart {
        run: u64,
        seq: u64,
        cols: u16,
        rows: u16,
        skipped: bool,
        index: u32,
        count: u32,
        bytes: Vec<u8>,
    },
    /// `bytes` is one zstd frame of output.
    Update {
        run: u64,
        seq: u64,
        bytes: Vec<u8>,
    },
    /// The bytes reached the PTY (`written`), not that Claude acted on them.
    /// `write_id` is the write's own.
    InputAck {
        epoch: Epoch,
        written: bool,
        write_id: u32,
    },
    StartResult {
        request_id: RequestId,
        session_id: SessionId,
    },
    Refused {
        reason: RefuseReason,
    },
    /// A `StartSession` refused, or that failed: named by its request, so a
    /// device with several starts, or other refusals, under way can tell.
    StartRefused {
        request_id: RequestId,
        reason: RefuseReason,
    },
    /// Control stream, after `Welcome` and whenever it changes: the host's
    /// projects, where a Controller may start a session.
    ProjectList {
        projects: Vec<ProjectInfo>,
    },
    /// Session stream, after `RequestEntries`: [Readable view] entries, new
    /// or changed. `reset`: drop every entry you have first (spec §6).
    Entries {
        #[serde(with = "crate::nested::list")]
        entries: Vec<Entry>,
        reset: bool,
        /// The lowest `seq` still in the host's window, past the "older in
        /// the terminal" note (seq 0): drop what you have below it.
        from: u64,
    },
    /// Session stream: no entries can be sent for this session; show the
    /// terminal.
    EntriesUnavailable {
        reason: EntriesUnavailable,
    },
    /// Control stream, after `Welcome` and whenever it changes: the host's
    /// [Plan limits], as its desktop shows them.
    Usage {
        #[serde(with = "crate::nested::one")]
        usage: PlanUsage,
    },
    /// Session stream with the screen off: the session's [Session run],
    /// after `Open` once the daemon named it and again for each new run, so
    /// a device reading entries can write `Compose` (spec §6). With the
    /// screen on, `Snapshot` names it.
    Run {
        run: u64,
    },
    /// Session stream: the write `write_id` (an `Input`, `Compose` or
    /// `Resize`) was refused, and why. Its own answer, never `Refused`.
    WriteRefused {
        write_id: u32,
        reason: RefuseReason,
    },
    /// Control stream, after `Welcome` (and again when it changes): where
    /// this host can be reached now, as a pairing code would say it: its
    /// `ip:port` addresses (LAN, Tailscale) and its relay, if any. The device
    /// keeps it for its next dial (ADR-0065).
    Reachable {
        addrs: Vec<String>,
        relay_url: Option<String>,
    },
    /// Control stream: how a `RelaySignInAsk` ended (ADR-0067).
    RelaySignInAnswer {
        answer: SignInAnswer,
    },
    /// Control stream: the answer to `ListFolders` `request`: the folder
    /// listed (its canonical path, the home folder's for `None`), its
    /// folders sorted by name, and `more` when there were more than sent.
    Folders {
        request: u32,
        path: String,
        #[serde(with = "crate::nested::list")]
        folders: Vec<FolderInfo>,
        more: bool,
    },
    /// Control stream: `AddProject` `request` saved (or found) project
    /// `project_id`; a start may name it now.
    ProjectAdded {
        request: u32,
        project_id: String,
    },
    /// Control stream: `ListFolders` or `AddProject` `request` was refused.
    FolderRefused {
        request: u32,
        reason: RefuseReason,
    },
    /// Session stream: the answer to `OlderEntries` `request`: entries just
    /// older than what the device has, oldest first, each `seq` 0 (older
    /// entries have none). `cursor` asks for the page before these; `more`:
    /// there are older ones still. `restart`: the cursor no longer matches
    /// (the session was rewound), so drop the older entries you have; these
    /// sit just below the window.
    OlderEntries {
        request: u32,
        #[serde(with = "crate::nested::list")]
        entries: Vec<Entry>,
        cursor: String,
        more: bool,
        restart: bool,
    },
    /// Session stream: part `index` of `count` of the answer to
    /// `RequestHistory` `request`. The parts' `bytes` joined in order are
    /// one zstd frame of the [Output history]'s raw output; `cols` is the
    /// session's width now, to draw it at. `count` 0: none could be had.
    History {
        request: u32,
        cols: u16,
        index: u32,
        count: u32,
        bytes: Vec<u8>,
    },
    /// Session stream (protocol minor 3): the answer to
    /// `RequestNewestHistory` `request` leaves out the `older` bytes of
    /// output kept before it. Sent before its `History` parts, only when
    /// something was left out.
    HistoryCut {
        request: u32,
        older: u32,
    },
}

/// One folder in a [Folder browsing] listing. A nested record (spec §3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderInfo {
    /// Its name, at most 255 bytes.
    pub name: String,
    /// A git repository's top.
    pub is_git: bool,
    /// A project on the host already.
    pub is_project: bool,
}

/// The folders of one folder, as a `Folders` answer carries them: what the
/// host's app lists and what a device's caller gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderListing {
    /// The folder listed, as its canonical path.
    pub path: String,
    /// Its folders, sorted by name, at most
    /// `kriyon_core::folder_browse::MAX_LISTED_FOLDERS`.
    pub folders: Vec<FolderInfo>,
    /// There were more than those.
    pub more: bool,
}

/// How a host answered a [Shared sign-in].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignInAnswer {
    /// None of these (a newer host's): sign in in the browser instead.
    Unknown,
    /// Approved: the device's own poll now gets its token.
    Approved,
    /// The person said no, or nobody answered in time.
    Declined,
    /// The host isn't signed in to our relay (or has no relay).
    HostSignedOut,
    /// The relay's service refused or couldn't be reached.
    Failed,
}

/// The host account's [Plan limits]: each window's use, `None` when Claude
/// hasn't reported it (or it reset since). A nested record (spec §3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanUsage {
    pub five_hour: Option<UsageWindow>,
    pub weekly: Option<UsageWindow>,
}

impl From<&kriyon_core::plan_limits::PlanLimits> for PlanUsage {
    /// As the desktop shows them: a whole percent, 0 to 100.
    fn from(limits: &kriyon_core::plan_limits::PlanLimits) -> Self {
        let window = |window: Option<kriyon_core::plan_limits::LimitWindow>| {
            window.map(|window| UsageWindow {
                // Rounded and clamped: always 0..=100, so the cast is exact.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                used_percent: window.used_percentage.round().clamp(0.0, 100.0) as u8,
                resets_at_ms: window.resets_at.checked_mul(1000),
            })
        };
        Self {
            five_hour: window(limits.five_hour),
            weekly: window(limits.seven_day),
        }
    }
}

/// One window's use: a whole percent (0–100) and when it resets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub used_percent: u8,
    /// Unix milliseconds.
    pub resets_at_ms: Option<i64>,
}

/// One [Readable view] entry. One that comes again with a `seq` the device
/// has replaces it in place.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The host's, per session, rising, never reused within a [Session run].
    pub seq: u64,
    #[serde(with = "crate::nested::one")]
    pub kind: EntryKind,
}

pub use kriyon_core::readable::{EntryKind, StepState};
pub use kriyon_core::work_report::ReportOutcome;

/// Why a session has no [Readable view] entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntriesUnavailable {
    /// The companion is off: the desktop shows no turns it can vouch for
    /// (ADR 0035, exact or off).
    CompanionOff,
    /// The session has no transcript yet.
    NoTranscript,
}

/// Device to host on `kriyon/pair/1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairFromDevice {
    /// `proof` is `HMAC-SHA256(secret, "kriyon pair v1" || device_id || host_id)`.
    PairRequest {
        device_name: String,
        proof: [u8; 32],
    },
    /// [Account pairing] (ADR-0067): no QR code, so no proof. The host
    /// accepts it only from a device its own relay account lists, and the
    /// person still types the code this device shows.
    AccountPairRequest { device_name: String },
}

/// Host to device on `kriyon/pair/1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairToDevice {
    Paired {
        host_name: String,
    },
    Refused {
        reason: RefuseReason,
    },
    /// The proof is right and this device took the pairing: show the code,
    /// with the role the computer offers and how long it waits for the code
    /// (ms). A device shows no code before this, so one that lost the race
    /// to a leaked QR code says pairing failed instead.
    ProofAccepted {
        role: Role,
        expires_in_ms: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_id_is_sixty_four_lowercase_hex_digits() {
        let id = [0xab; 32];
        let text = hex(&id);
        assert_eq!(text, "ab".repeat(32));
        assert_eq!(parse_id_hex(&text), Some(id));
        for bad in [
            String::new(),
            "ab".repeat(31),
            "ab".repeat(33),
            "AB".repeat(32),
            "zz".repeat(32),
            format!("{}é", "a".repeat(62)),
            "../".repeat(21) + "a",
        ] {
            assert!(parse_id_hex(&bad).is_none(), "{bad:?}");
        }
    }

    fn tag<T: Serialize>(message: &T) -> u8 {
        postcard::to_allocvec(message).expect("encodes")[0]
    }

    const EPOCH: Epoch = Epoch {
        host_boot_id: 1,
        counter: 2,
    };

    fn info() -> SessionInfo {
        SessionInfo {
            id: "s".into(),
            title: "t".into(),
            project_id: "p".into(),
            status: SessionStatus::Idle,
            standing: StandingState::Unknown,
            needs_you: false,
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

    /// A session's title is the person's, or Claude's: it may carry a
    /// secret, and any length. Devices get it redacted and cut.
    #[test]
    fn a_session_title_reaches_devices_redacted_and_cut() {
        let entry = |title: String| SessionListEntry {
            id: "s1".into(),
            title,
            project_id: "p1".into(),
            status: SessionStatus::Idle,
            standing: StandingState::Idle,
            needs_you: false,
            dialog_open: false,
            last_change_ms: 0,
            digest: SessionDigest::default(),
        };
        let secret = SessionInfo::from(entry("use sk-ant-abcdefghijklmnop".into()));
        assert!(
            !secret.title.contains("sk-ant-abcdefghijklmnop"),
            "the title kept the key"
        );
        let long = SessionInfo::from(entry("x".repeat(5_000)));
        assert!(
            long.title.len() <= crate::authorize::MAX_TITLE,
            "{}",
            long.title.len()
        );
    }

    /// A device shows what the desktop's list shows, field for field.
    #[test]
    fn a_session_entry_reaches_the_device_whole() {
        let entry = SessionListEntry {
            id: "s1".into(),
            title: "Fix login".into(),
            project_id: "p1".into(),
            status: SessionStatus::Waiting,
            standing: StandingState::AwaitingInput,
            needs_you: true,
            dialog_open: true,
            last_change_ms: 1_700_000_000_000,
            digest: SessionDigest {
                question: Some(Question {
                    text: "Which db?".into(),
                    options: vec!["Postgres".into()],
                }),
                activity: Some("Bash · pnpm test".into()),
                running_since_ms: Some(1_699_999_999_000),
                turn_summary: Some("Fixed it.".into()),
                question_asked_at: Some("2026-07-02T10:00:00Z".into()),
                diff: Some(Diff {
                    files: 2,
                    added: 10,
                    removed: 3,
                }),
            },
        };
        let sent = SessionInfo::from(entry);
        assert_eq!(
            sent,
            SessionInfo {
                id: "s1".into(),
                title: "Fix login".into(),
                project_id: "p1".into(),
                status: SessionStatus::Waiting,
                standing: StandingState::AwaitingInput,
                needs_you: true,
                dialog_open: true,
                last_change_ms: 1_700_000_000_000,
                question: Some(Question {
                    text: "Which db?".into(),
                    options: vec!["Postgres".into()],
                }),
                activity: Some("Bash · pnpm test".into()),
                running_since_ms: Some(1_699_999_999_000),
                turn_summary: Some("Fixed it.".into()),
                question_asked_at: Some("2026-07-02T10:00:00Z".into()),
                diff: Some(Diff {
                    files: 2,
                    added: 10,
                    removed: 3,
                }),
            }
        );
    }

    /// The codec's limits name message kinds; each kind is the tag on the wire.
    #[test]
    fn every_device_message_kind_is_its_tag() {
        for (message, _) in device_samples() {
            assert_eq!(
                u32::from(tag(&message)),
                message.kind() as u32,
                "{message:?}"
            );
            assert_eq!(
                FromDeviceKind::from_tag(message.kind() as u32),
                Some(message.kind())
            );
        }
        assert_eq!(FromDeviceKind::from_tag(99), None);
    }

    /// The tag of every message is part of the protocol: a reorder must fail
    /// here, not on a phone.
    #[test]
    fn device_to_host_tags_are_fixed() {
        for (message, expected) in device_samples() {
            assert_eq!(tag(&message), expected, "{message:?}");
        }
    }

    fn device_samples() -> [(FromDevice, u8); 20] {
        let s = || "s".to_string();
        [
            (
                FromDevice::Hello {
                    app_version: s(),
                    protocol_minor: 0,
                },
                0,
            ),
            (
                FromDevice::Open {
                    session_id: s(),
                    screen: true,
                },
                1,
            ),
            (FromDevice::Resync, 2),
            (FromDevice::RequestEntries { since: 0 }, 3),
            (FromDevice::TakeControl { session_id: s() }, 4),
            (
                FromDevice::Input {
                    run: 0,
                    epoch: EPOCH,
                    seen_seq: 0,
                    bytes: vec![],
                    write_id: 0,
                },
                5,
            ),
            (
                FromDevice::Compose {
                    run: 0,
                    epoch: EPOCH,
                    text: s(),
                    write_id: 0,
                },
                6,
            ),
            (
                FromDevice::Resize {
                    run: 0,
                    epoch: EPOCH,
                    cols: 80,
                    rows: 24,
                    write_id: 0,
                },
                7,
            ),
            (
                FromDevice::StartSession {
                    request_id: [0; 16],
                    project_id: s(),
                    title: None,
                    worktree: false,
                },
                8,
            ),
            (
                FromDevice::PushToken {
                    key_id: 1,
                    sealed: vec![],
                },
                9,
            ),
            (FromDevice::StopEntries, 10),
            (FromDevice::Screen { on: true }, 11),
            (FromDevice::ReleaseControl { session_id: s() }, 12),
            (FromDevice::ForgetPushToken, 13),
            (
                FromDevice::RelaySignInAsk {
                    user_code: "ABCD1234".into(),
                },
                14,
            ),
            (
                FromDevice::ListFolders {
                    request: 1,
                    path: None,
                },
                15,
            ),
            (
                FromDevice::AddProject {
                    request: 1,
                    path: s(),
                    new_folder: None,
                },
                16,
            ),
            (
                FromDevice::OlderEntries {
                    request: 1,
                    below: 1,
                    cursor: s(),
                },
                17,
            ),
            (FromDevice::RequestHistory { request: 1 }, 18),
            (FromDevice::RequestNewestHistory { request: 1 }, 19),
        ]
    }

    /// The codec skips a tag past the count it knows as unknown, so a new
    /// message counts only once the count moves with it.
    #[test]
    fn the_codec_knows_every_tag_up_to_the_newest() {
        use crate::codec::Wire;
        assert_eq!(
            <FromDevice as Wire>::KNOWN_TAGS as usize,
            FromDeviceKind::ALL.len()
        );
        let newest = ToDevice::HistoryCut {
            request: 1,
            older: 1,
        };
        assert_eq!(<ToDevice as Wire>::KNOWN_TAGS, u32::from(tag(&newest)) + 1);
    }

    /// Appended: a [Shared sign-in]'s ask and its answer (ADR-0067).
    #[test]
    fn a_shared_sign_in_takes_the_next_tags() {
        assert_eq!(
            tag(&ToDevice::RelaySignInAnswer {
                answer: SignInAnswer::Approved
            }),
            19
        );
        let answers = [
            (SignInAnswer::Unknown, 0),
            (SignInAnswer::Approved, 1),
            (SignInAnswer::Declined, 2),
            (SignInAnswer::HostSignedOut, 3),
            (SignInAnswer::Failed, 4),
        ];
        for (answer, expected) in answers {
            assert_eq!(tag(&answer), expected, "{answer:?}");
        }
    }

    /// Appended: [Folder browsing]'s answers (ADR-0068).
    #[test]
    fn folder_browsing_takes_the_next_tags() {
        let listing = ToDevice::Folders {
            request: 1,
            path: "/Users/me".into(),
            folders: vec![FolderInfo {
                name: "app".into(),
                is_git: true,
                is_project: false,
            }],
            more: false,
        };
        assert_eq!(tag(&listing), 20);
        let added = ToDevice::ProjectAdded {
            request: 1,
            project_id: "/Users/me/app".into(),
        };
        assert_eq!(tag(&added), 21);
        let refused = ToDevice::FolderRefused {
            request: 1,
            reason: RefuseReason::FolderNotAllowed,
        };
        assert_eq!(tag(&refused), 22);
    }

    /// A listing's folders are nested records: a newer host may give each
    /// more, and an older device still reads them.
    #[test]
    fn a_listing_round_trips() {
        let listing = ToDevice::Folders {
            request: 7,
            path: "/Users/me".into(),
            folders: vec![FolderInfo {
                name: "app".into(),
                is_git: true,
                is_project: true,
            }],
            more: true,
        };
        let bytes = postcard::to_allocvec(&listing).expect("encodes");
        assert_eq!(
            postcard::from_bytes::<ToDevice>(&bytes).expect("decodes"),
            listing
        );
    }

    /// Appended (spec §8: only appends from the first release on): the host
    /// says where it can be reached now (ADR-0065).
    #[test]
    fn reachable_takes_the_next_tag() {
        let reachable = ToDevice::Reachable {
            addrs: vec!["10.0.0.7:49731".into()],
            relay_url: Some("https://relay.example.test/".into()),
        };
        assert_eq!(tag(&reachable), 18);
        assert_eq!(
            tag(&ToDevice::WriteRefused {
                write_id: 1,
                reason: RefuseReason::Stale
            }),
            17,
            "the one before"
        );
    }

    #[test]
    fn host_to_device_tags_are_fixed() {
        let s = || "s".to_string();
        let cases: [(ToDevice, u8); 13] = [
            (
                ToDevice::Welcome {
                    host_name: s(),
                    protocol_minor: 0,
                    role: Role::Viewer,
                    sessions: vec![],
                },
                0,
            ),
            (ToDevice::Heartbeat { seq: 0, at: 0 }, 1),
            (ToDevice::SessionList { sessions: vec![] }, 2),
            (ToDevice::SessionStatus { session: info() }, 3),
            (
                ToDevice::Control {
                    session_id: s(),
                    holder: Holder::Host,
                    epoch: EPOCH,
                },
                4,
            ),
            (
                ToDevice::Snapshot {
                    run: 0,
                    seq: 0,
                    cols: 80,
                    rows: 24,
                    bytes: vec![],
                    skipped: false,
                },
                5,
            ),
            (
                ToDevice::SnapshotPart {
                    run: 0,
                    seq: 0,
                    cols: 80,
                    rows: 24,
                    skipped: false,
                    index: 0,
                    count: 1,
                    bytes: vec![],
                },
                6,
            ),
            (
                ToDevice::Update {
                    run: 0,
                    seq: 0,
                    bytes: vec![],
                },
                7,
            ),
            (
                ToDevice::InputAck {
                    epoch: EPOCH,
                    written: true,
                    write_id: 0,
                },
                8,
            ),
            (
                ToDevice::StartResult {
                    request_id: [0; 16],
                    session_id: s(),
                },
                9,
            ),
            (
                ToDevice::Refused {
                    reason: RefuseReason::Stale,
                },
                10,
            ),
            (
                ToDevice::StartRefused {
                    request_id: [0; 16],
                    reason: RefuseReason::StartFailed,
                },
                11,
            ),
            (
                ToDevice::ProjectList {
                    projects: vec![ProjectInfo {
                        id: "p".into(),
                        name: "app".into(),
                        parked: false,
                    }],
                },
                12,
            ),
        ];
        for (message, expected) in cases {
            assert_eq!(tag(&message), expected, "{message:?}");
        }
    }

    #[test]
    fn readable_view_tags_are_fixed() {
        let entries = ToDevice::Entries {
            entries: vec![Entry {
                seq: 1,
                kind: EntryKind::Note { text: "n".into() },
            }],
            reset: true,
            from: 1,
        };
        assert_eq!(tag(&entries), 13);
        let unavailable = ToDevice::EntriesUnavailable {
            reason: EntriesUnavailable::CompanionOff,
        };
        assert_eq!(tag(&unavailable), 14);
    }

    #[test]
    fn entry_numbers_are_fixed() {
        let s = String::new;
        let kinds = [
            (EntryKind::You { text: s() }, 0),
            (
                EntryKind::Claude {
                    text: s(),
                    done: false,
                },
                1,
            ),
            (
                EntryKind::Step {
                    name: s(),
                    target: s(),
                    state: StepState::Running,
                },
                2,
            ),
            (
                EntryKind::Report {
                    summary: s(),
                    outcome: ReportOutcome::Update,
                    event: s(),
                },
                3,
            ),
            (
                EntryKind::Asking {
                    header: s(),
                    question: s(),
                    options: vec![],
                },
                4,
            ),
            (EntryKind::Note { text: s() }, 5),
        ];
        for (kind, expected) in kinds {
            assert_eq!(tag(&kind), expected, "{kind:?}");
        }
        let states = [StepState::Running, StepState::Done, StepState::Failed];
        for (state, expected) in states.into_iter().zip(0..) {
            assert_eq!(tag(&state), expected, "{state:?}");
        }
        let reasons = [
            EntriesUnavailable::CompanionOff,
            EntriesUnavailable::NoTranscript,
        ];
        for (reason, expected) in reasons.into_iter().zip(0..) {
            assert_eq!(tag(&reason), expected, "{reason:?}");
        }
        let outcomes = [
            ReportOutcome::Update,
            ReportOutcome::Completed,
            ReportOutcome::Failed,
            ReportOutcome::Stopped,
            ReportOutcome::Event,
        ];
        for (outcome, expected) in outcomes.into_iter().zip(0..) {
            assert_eq!(tag(&outcome), expected, "{outcome:?}");
        }
    }

    /// A host from before a question's time was sent: its record ends one
    /// field sooner, and reads as a question with no time.
    #[test]
    fn a_session_from_a_host_that_sends_no_question_time_reads_without_one() {
        let mut record = postcard::to_allocvec(&info()).expect("encodes");
        // The last field, `None`: one zero byte.
        assert_eq!(record.pop(), Some(0));
        let mut bytes = vec![3, u8::try_from(record.len()).expect("small")];
        bytes.extend_from_slice(&record);
        let read: ToDevice = postcard::from_bytes(&bytes).expect("decodes");
        assert_eq!(read, ToDevice::SessionStatus { session: info() });
    }

    /// Session entries and readable-view entries are nested records (spec
    /// §3): each one's bytes, length first, so they can grow.
    #[test]
    fn session_and_readable_entries_go_as_nested_records() {
        let record = postcard::to_allocvec(&info()).expect("encodes");
        let status =
            postcard::to_allocvec(&ToDevice::SessionStatus { session: info() }).expect("encodes");
        let mut expected = vec![3, u8::try_from(record.len()).expect("small")];
        expected.extend_from_slice(&record);
        assert_eq!(status, expected);

        let list = postcard::to_allocvec(&ToDevice::SessionList {
            sessions: vec![info()],
        })
        .expect("encodes");
        let mut expected = vec![2, 1, u8::try_from(record.len()).expect("small")];
        expected.extend_from_slice(&record);
        assert_eq!(list, expected);

        let entries = postcard::to_allocvec(&ToDevice::Entries {
            entries: vec![Entry {
                seq: 7,
                kind: EntryKind::Note { text: "n".into() },
            }],
            reset: true,
            from: 1,
        })
        .expect("encodes");
        // Tag, one entry of 5 bytes: seq 7, then its kind of 3 bytes (Note,
        // "n"); then reset and from.
        assert_eq!(entries, [13, 1, 5, 7, 3, 5, 1, b'n', 1, 1]);
    }

    /// Appended: a page of older entries (protocol minor 2), its entries
    /// nested like `Entries`'.
    #[test]
    fn older_entries_take_the_next_tags() {
        let page = postcard::to_allocvec(&ToDevice::OlderEntries {
            request: 2,
            entries: vec![Entry {
                seq: 0,
                kind: EntryKind::Note { text: "n".into() },
            }],
            cursor: "k".into(),
            more: true,
            restart: false,
        })
        .expect("encodes");
        // Tag 23, request 2, one entry of 5 bytes (seq 0, its kind of 3
        // bytes), the cursor "k", more, restart.
        assert_eq!(page, [23, 2, 1, 5, 0, 3, 5, 1, b'n', 1, b'k', 1, 0]);
        const { assert!(PROTOCOL_MINOR >= OLDER_ENTRIES_MINOR) };
    }

    #[test]
    fn plan_limits_go_as_whole_percents_and_milliseconds() {
        use kriyon_core::plan_limits::{LimitWindow, PlanLimits};
        let usage = PlanUsage::from(&PlanLimits {
            five_hour: Some(LimitWindow {
                used_percentage: 41.6,
                resets_at: 1_700_000_000,
            }),
            seven_day: Some(LimitWindow {
                used_percentage: 130.0,
                resets_at: 5,
            }),
        });
        assert_eq!(
            usage,
            PlanUsage {
                five_hour: Some(UsageWindow {
                    used_percent: 42,
                    resets_at_ms: Some(1_700_000_000_000),
                }),
                weekly: Some(UsageWindow {
                    used_percent: 100,
                    resets_at_ms: Some(5_000),
                }),
            }
        );
        assert_eq!(
            PlanUsage::from(&PlanLimits::default()),
            PlanUsage::default()
        );
    }

    #[test]
    fn the_usage_and_run_tags_are_fixed() {
        let usage = ToDevice::Usage {
            usage: PlanUsage::default(),
        };
        assert_eq!(tag(&usage), 15);
        assert_eq!(tag(&ToDevice::Run { run: 1 }), 16);
        assert_eq!(
            tag(&ToDevice::WriteRefused {
                write_id: 1,
                reason: RefuseReason::Stale
            }),
            17
        );
    }

    #[test]
    fn pairing_tags_are_fixed() {
        let request = PairFromDevice::PairRequest {
            device_name: "phone".into(),
            proof: [0; 32],
        };
        assert_eq!(tag(&request), 0);
        // Appended: [Account pairing] (ADR-0067).
        let by_account = PairFromDevice::AccountPairRequest {
            device_name: "phone".into(),
        };
        assert_eq!(tag(&by_account), 1);
        assert_eq!(
            <PairFromDevice as crate::codec::Wire>::KNOWN_TAGS,
            2,
            "the codec knows it"
        );
        let paired = PairToDevice::Paired {
            host_name: "mac".into(),
        };
        assert_eq!(tag(&paired), 0);
        let refused = PairToDevice::Refused {
            reason: RefuseReason::NotPaired,
        };
        assert_eq!(tag(&refused), 1);
        assert_eq!(
            tag(&PairToDevice::ProofAccepted {
                role: Role::Viewer,
                expires_in_ms: 0
            }),
            2
        );
    }

    /// Reasons and statuses are fields, so their order is on the wire too.
    #[test]
    fn reason_status_role_and_holder_numbers_are_fixed() {
        let reasons = [
            RefuseReason::NotPaired,
            RefuseReason::NoSuchSession,
            RefuseReason::NotAllowed,
            RefuseReason::NotInControl,
            RefuseReason::Stale,
            RefuseReason::OutOfRange,
            RefuseReason::DialogOpen,
            RefuseReason::FolderNotAllowed,
            RefuseReason::UnknownMessage,
            RefuseReason::TooOld { min_minor: 0 },
            RefuseReason::NoSuchProject,
            RefuseReason::ScreenTooLarge,
            RefuseReason::StartFailed,
        ];
        for (n, reason) in reasons.iter().enumerate() {
            assert_eq!(usize::from(tag(reason)), n, "{reason:?}");
        }
        let statuses = [
            SessionStatus::Idle,
            SessionStatus::Running,
            SessionStatus::Waiting,
            SessionStatus::Done,
            SessionStatus::Error,
        ];
        for (n, status) in statuses.iter().enumerate() {
            assert_eq!(usize::from(tag(status)), n, "{status:?}");
        }
        let standings = [
            StandingState::Running,
            StandingState::AwaitingInput,
            StandingState::Changed,
            StandingState::Idle,
            StandingState::Unknown,
        ];
        for (n, standing) in standings.iter().enumerate() {
            assert_eq!(usize::from(tag(standing)), n, "{standing:?}");
        }
        assert_eq!(tag(&Role::Viewer), 0);
        assert_eq!(tag(&Role::Controller), 1);
        assert_eq!(tag(&Holder::Host), 0);
        assert_eq!(tag(&Holder::Device([0; 32])), 1);
    }

    #[test]
    fn the_most_typing_a_device_sends_fits_one_input_whatever_its_fields() {
        let input = |len: usize| FromDevice::Input {
            run: u64::MAX,
            epoch: Epoch {
                host_boot_id: u64::MAX,
                counter: u64::MAX,
            },
            seen_seq: u64::MAX,
            bytes: vec![0; len],
            write_id: 0,
        };
        assert!(crate::codec::encode(&input(MAX_INPUT_BYTES)).is_ok());
    }

    #[test]
    fn every_message_comes_back_as_it_went() {
        let message = FromDevice::Input {
            run: u64::MAX,
            epoch: EPOCH,
            seen_seq: 300,
            bytes: b"y\r".to_vec(),
            write_id: 0,
        };
        let bytes = postcard::to_allocvec(&message).expect("encodes");
        assert_eq!(postcard::from_bytes::<FromDevice>(&bytes), Ok(message));
    }
}
