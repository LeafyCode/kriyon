//! The [Remote audit log]'s pure half: what a host records about [Remote
//! access], and each record's one line. The host's IO half only appends the
//! lines this makes, so what may be written is decided, and tested, here.
//!
//! A record never carries a secret or anything a device sent as payload: no
//! pairing code or invite, no relay pass or token, no typed text, no screen
//! bytes, no folder path, no address. A device is named by its short id and
//! the name it was paired under.

use crate::message::{hex, EndpointId, RefuseReason, Role};

/// The first 8 hex digits of a device's id: enough to tell devices apart in
/// a log, and no more of it.
#[must_use]
pub fn short_id(device: &EndpointId) -> String {
    hex(&device[..4])
}

/// How a [Device sign-in] or a [Shared sign-in] ended, as the log says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInEnd {
    Approved,
    Declined,
    /// It ran out of time, or the relay's API couldn't be reached.
    Failed,
}

/// Why a dial wasn't let in, before any stream was served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialRefusal {
    /// A device that isn't paired (or was removed) dialed for sessions.
    NotPaired,
    /// A device dialed to pair while no pairing was open.
    NoPairingOpen,
    /// A pairing request with a bad name or a wrong proof.
    BadPairRequest,
    /// An [Account pairing] from a device the relay account doesn't list.
    NotOnAccount,
    /// An [Account pairing] asked while another device held the pairing.
    PairingBusy,
    /// More [Account pairing]s asked than the host takes up in a minute.
    AskedTooOften,
    /// A protocol the host doesn't speak.
    UnknownProtocol,
}

/// One thing the host records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuditEvent {
    /// [Remote access] came on or went off: the person's switch, or the
    /// endpoint rebuilt ([`Self::EndpointRebuilt`] says so first).
    RemoteAccess { on: bool },
    /// The host's endpoint is rebuilt (a new relay pass, a new port):
    /// remote access goes off and comes back on, and its links reconnect.
    /// Nobody turned anything off.
    EndpointRebuilt,
    /// The person started a [Pairing] for `role`: a QR code is up.
    PairingStarted { role: Role },
    /// The person stopped the pairing in progress.
    PairingStopped,
    /// A device took the pairing (by QR code, or through the [Relay account])
    /// and the person is asked for its code.
    PairingAsked {
        device: EndpointId,
        name: String,
        by_account: bool,
    },
    /// A dial that wasn't let in.
    DialRefused {
        device: EndpointId,
        why: DialRefusal,
    },
    /// So many dials were refused that the rest go unrecorded for a while.
    DialsRefusedTooOften,
    /// The person typed a wrong [Pairing code].
    PairingWrongCode { device: EndpointId, tries_left: u32 },
    /// Three wrong codes (or the device couldn't be kept) ended the pairing.
    PairingBurned { device: EndpointId },
    /// A device was paired and stored.
    Paired {
        device: EndpointId,
        name: String,
        role: Role,
    },
    /// A [Paired device]'s [Remote link] opened.
    DeviceConnected { device: EndpointId, role: Role },
    /// A paired device's [Remote link] closed.
    DeviceDisconnected { device: EndpointId },
    /// A paired device links so often that its links go unrecorded for a
    /// while.
    LinkedTooOften { device: EndpointId },
    /// The person renamed a paired device.
    DeviceRenamed { device: EndpointId, name: String },
    /// The person changed a paired device's role.
    RoleChanged { device: EndpointId, role: Role },
    /// The person removed a paired device.
    DeviceRemoved { device: EndpointId },
    /// The host's one check refused a paired device's message.
    Refused {
        device: EndpointId,
        reason: RefuseReason,
        stream: &'static str,
    },
    /// A device is refused so often that more refusals go unrecorded (and
    /// unanswered) for a while.
    RefusedTooOften { device: EndpointId },
    /// A Controller started a session from afar ([Remote start]).
    SessionStarted { device: EndpointId, session: String },
    /// A Controller saved a folder as a project ([Folder browsing]).
    ProjectAdded { device: EndpointId },
    /// A [Device sign-in] to the relay began on this computer.
    RelaySignInStarted,
    /// How this computer's device sign-in ended.
    RelaySignIn { end: SignInEnd },
    /// The person signed this computer out of the relay.
    RelaySignedOut,
    /// The person removed a device from the [Relay account].
    RelayDeviceRemoved,
    /// A paired device asked to be signed in with this computer's relay
    /// account ([Shared sign-in]).
    SharedSignInAsked { device: EndpointId },
    /// How that ask ended.
    SharedSignIn { device: EndpointId, end: SignInEnd },
}

const fn role_word(role: Role) -> &'static str {
    match role {
        Role::Viewer => "viewer",
        Role::Controller => "controller",
    }
}

const fn dial_word(why: DialRefusal) -> &'static str {
    match why {
        DialRefusal::NotPaired => "not_paired",
        DialRefusal::NoPairingOpen => "no_pairing_open",
        DialRefusal::BadPairRequest => "bad_pair_request",
        DialRefusal::NotOnAccount => "not_on_account",
        DialRefusal::PairingBusy => "pairing_busy",
        DialRefusal::AskedTooOften => "asked_too_often",
        DialRefusal::UnknownProtocol => "unknown_protocol",
    }
}

const fn end_word(end: SignInEnd) -> &'static str {
    match end {
        SignInEnd::Approved => "approved",
        SignInEnd::Declined => "declined",
        SignInEnd::Failed => "failed",
    }
}

/// A refusal's name alone (`TooOld`, not its fields).
fn reason_word(reason: RefuseReason) -> String {
    let debug = format!("{reason:?}");
    debug
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A record's fields after `at` and `event`, in the order written.
struct Fields(String);

impl Fields {
    fn new(at_secs: u64, event: &str) -> Self {
        let at = kriyon_core::utc::iso_utc(at_secs, 0);
        Self(format!(r#"{{"at":"{at}","event":"{event}""#))
    }

    /// Add `key` with `json`, a value already written as JSON.
    fn json(mut self, key: &str, json: &str) -> Self {
        for part in [",\"", key, "\":", json] {
            self.0.push_str(part);
        }
        self
    }

    /// Add `key`: `value` as JSON text, so no value can end the line or
    /// start a record of its own.
    fn text(self, key: &str, value: &str) -> Self {
        self.json(key, &serde_json::Value::from(value).to_string())
    }

    fn device(self, device: &EndpointId) -> Self {
        self.text("device", &short_id(device))
    }

    fn flag(self, key: &str, value: bool) -> Self {
        self.json(key, if value { "true" } else { "false" })
    }

    fn number(self, key: &str, value: u32) -> Self {
        self.json(key, &value.to_string())
    }

    fn end(mut self) -> String {
        self.0.push('}');
        self.0
    }
}

impl AuditEvent {
    /// The record's one line, without a line break: a JSON object with `at`
    /// (UTC, to the second, `at_secs` after 1970), `event`, and the event's
    /// own fields.
    #[must_use]
    pub fn line(&self, at_secs: u64) -> String {
        let record = |event: &str| Fields::new(at_secs, event);
        match self {
            Self::RemoteAccess { on: true } => record("remote_access_on").end(),
            Self::RemoteAccess { on: false } => record("remote_access_off").end(),
            Self::EndpointRebuilt => record("endpoint_rebuilt").end(),
            Self::PairingStarted { role } => record("pairing_started")
                .text("role", role_word(*role))
                .end(),
            Self::PairingStopped => record("pairing_stopped").end(),
            Self::PairingAsked {
                device,
                name,
                by_account,
            } => record("pairing_asked")
                .device(device)
                .text("name", name)
                .flag("by_account", *by_account)
                .end(),
            Self::DialRefused { device, why } => record("dial_refused")
                .device(device)
                .text("why", dial_word(*why))
                .end(),
            Self::DialsRefusedTooOften => record("dials_refused_too_often").end(),
            Self::PairingWrongCode { device, tries_left } => record("pairing_wrong_code")
                .device(device)
                .number("tries_left", *tries_left)
                .end(),
            Self::PairingBurned { device } => record("pairing_burned").device(device).end(),
            Self::Paired { device, name, role } => record("paired")
                .device(device)
                .text("name", name)
                .text("role", role_word(*role))
                .end(),
            Self::DeviceConnected { device, role } => record("device_connected")
                .device(device)
                .text("role", role_word(*role))
                .end(),
            Self::DeviceDisconnected { device } => {
                record("device_disconnected").device(device).end()
            }
            Self::DeviceRenamed { device, name } => record("device_renamed")
                .device(device)
                .text("name", name)
                .end(),
            Self::RoleChanged { device, role } => record("role_changed")
                .device(device)
                .text("role", role_word(*role))
                .end(),
            Self::DeviceRemoved { device } => record("device_removed").device(device).end(),
            Self::Refused {
                device,
                reason,
                stream,
            } => record("refused")
                .device(device)
                .text("reason", &reason_word(*reason))
                .text("stream", stream)
                .end(),
            Self::RefusedTooOften { device } => record("refused_too_often").device(device).end(),
            Self::LinkedTooOften { device } => record("linked_too_often").device(device).end(),
            Self::SessionStarted { device, session } => record("session_started")
                .device(device)
                .text("session", session)
                .end(),
            Self::ProjectAdded { device } => record("project_added").device(device).end(),
            Self::RelaySignInStarted => record("relay_sign_in_started").end(),
            Self::RelaySignIn { end } => record("relay_sign_in").text("end", end_word(*end)).end(),
            Self::RelaySignedOut => record("relay_signed_out").end(),
            Self::RelayDeviceRemoved => record("relay_device_removed").end(),
            Self::SharedSignInAsked { device } => {
                record("shared_sign_in_asked").device(device).end()
            }
            Self::SharedSignIn { device, end } => record("shared_sign_in")
                .device(device)
                .text("end", end_word(*end))
                .end(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: EndpointId = [0xab; 32];
    /// 2026-11-15 06:30:05 UTC.
    const AT: u64 = 1_794_724_205;

    fn parsed(event: &AuditEvent) -> serde_json::Value {
        let line = event.line(AT);
        assert!(!line.contains('\n'), "one line: {line}");
        serde_json::from_str(&line).expect("a JSON object")
    }

    #[test]
    fn a_record_says_when_and_what_first() {
        let line = AuditEvent::RemoteAccess { on: true }.line(AT);
        assert_eq!(
            line,
            r#"{"at":"2026-11-15T06:30:05+00:00","event":"remote_access_on"}"#
        );
        assert_eq!(
            parsed(&AuditEvent::RemoteAccess { on: false })["event"],
            "remote_access_off"
        );
    }

    #[test]
    fn a_device_is_named_by_its_short_id_and_its_name() {
        let paired = AuditEvent::Paired {
            device: PHONE,
            name: "Work phone".into(),
            role: Role::Controller,
        };
        assert_eq!(
            paired.line(AT),
            r#"{"at":"2026-11-15T06:30:05+00:00","event":"paired","device":"abababab","name":"Work phone","role":"controller"}"#
        );
        assert!(
            !paired.line(AT).contains(&hex(&PHONE)),
            "never the whole key"
        );
    }

    #[test]
    fn a_name_cant_end_the_line_or_forge_a_record() {
        let forged = AuditEvent::PairingAsked {
            device: PHONE,
            name: "x\"}\n{\"at\":\"1\",\"event\":\"paired\"".into(),
            by_account: true,
        };
        let record = parsed(&forged);
        assert_eq!(record["event"], "pairing_asked");
        assert_eq!(record["name"], "x\"}\n{\"at\":\"1\",\"event\":\"paired\"");
        assert_eq!(record["by_account"], true);
    }

    #[test]
    fn a_refusal_names_its_reason_and_stream_and_nothing_sent() {
        let record = parsed(&AuditEvent::Refused {
            device: PHONE,
            reason: RefuseReason::TooOld { min_minor: 3 },
            stream: "control",
        });
        assert_eq!(record["event"], "refused");
        assert_eq!(record["reason"], "TooOld", "the name alone");
        assert_eq!(record["stream"], "control");
        assert_eq!(
            parsed(&AuditEvent::DialRefused {
                device: PHONE,
                why: DialRefusal::NotPaired,
            })["why"],
            "not_paired"
        );
    }

    #[test]
    fn every_event_is_one_line_with_its_own_name() {
        let events = [
            AuditEvent::RemoteAccess { on: true },
            AuditEvent::RemoteAccess { on: false },
            AuditEvent::EndpointRebuilt,
            AuditEvent::PairingStarted { role: Role::Viewer },
            AuditEvent::PairingStopped,
            AuditEvent::PairingAsked {
                device: PHONE,
                name: "Phone".into(),
                by_account: false,
            },
            AuditEvent::DialRefused {
                device: PHONE,
                why: DialRefusal::BadPairRequest,
            },
            AuditEvent::DialsRefusedTooOften,
            AuditEvent::PairingWrongCode {
                device: PHONE,
                tries_left: 2,
            },
            AuditEvent::PairingBurned { device: PHONE },
            AuditEvent::Paired {
                device: PHONE,
                name: "Phone".into(),
                role: Role::Viewer,
            },
            AuditEvent::DeviceConnected {
                device: PHONE,
                role: Role::Controller,
            },
            AuditEvent::DeviceDisconnected { device: PHONE },
            AuditEvent::DeviceRenamed {
                device: PHONE,
                name: "Phone".into(),
            },
            AuditEvent::RoleChanged {
                device: PHONE,
                role: Role::Viewer,
            },
            AuditEvent::DeviceRemoved { device: PHONE },
            AuditEvent::Refused {
                device: PHONE,
                reason: RefuseReason::NotAllowed,
                stream: "session",
            },
            AuditEvent::RefusedTooOften { device: PHONE },
            AuditEvent::LinkedTooOften { device: PHONE },
            AuditEvent::SessionStarted {
                device: PHONE,
                session: "s-1".into(),
            },
            AuditEvent::ProjectAdded { device: PHONE },
            AuditEvent::RelaySignInStarted,
            AuditEvent::RelaySignIn {
                end: SignInEnd::Approved,
            },
            AuditEvent::RelaySignedOut,
            AuditEvent::RelayDeviceRemoved,
            AuditEvent::SharedSignInAsked { device: PHONE },
            AuditEvent::SharedSignIn {
                device: PHONE,
                end: SignInEnd::Declined,
            },
        ];
        let mut names = std::collections::HashSet::new();
        for event in &events {
            let record = parsed(event);
            assert_eq!(record["at"], "2026-11-15T06:30:05+00:00");
            let name = record["event"].as_str().expect("named").to_string();
            assert!(names.insert(name.clone()), "{name} names two events");
        }
        assert_eq!(names.len(), events.len());
    }

    #[test]
    fn tries_left_is_a_number() {
        let record = parsed(&AuditEvent::PairingWrongCode {
            device: PHONE,
            tries_left: 2,
        });
        assert_eq!(record["tries_left"], 2);
    }
}
