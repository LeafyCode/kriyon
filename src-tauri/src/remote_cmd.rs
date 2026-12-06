//! Commands for [Remote access]: the switch, pairing and the paired devices.
//! Every argument comes from the webview and is checked here (trust boundary);
//! what the host does lives in [`kriyon_remote_link::host_runtime`].

use serde::{Deserialize, Serialize};

use kriyon_remote::audit::AuditEvent;
use kriyon_remote::message::{hex, Role};

/// The longest name the person may give a device, in bytes, as for the name
/// a device gives itself.
const MAX_DEVICE_NAME: usize = kriyon_remote::pairing::MAX_DEVICE_NAME;

/// A role as the webview names it. Anything else is refused by serde.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RoleArg {
    Viewer,
    Controller,
}

impl From<RoleArg> for Role {
    fn from(role: RoleArg) -> Self {
        match role {
            RoleArg::Viewer => Self::Viewer,
            RoleArg::Controller => Self::Controller,
        }
    }
}

impl From<Role> for RoleArg {
    fn from(role: Role) -> Self {
        match role {
            Role::Viewer => Self::Viewer,
            Role::Controller => Self::Controller,
        }
    }
}

/// A device id from the webview: exactly 64 lowercase hex digits.
///
/// # Errors
/// A message for any other text.
pub fn parse_device_id(text: &str) -> Result<[u8; 32], String> {
    kriyon_remote::message::parse_id_hex(text)
        .ok_or_else(|| "a device id is 64 lowercase hex digits".to_string())
}

/// A pairing code from the webview: exactly six ASCII digits.
///
/// # Errors
/// A message for any other text.
pub fn check_code_text(code: &str) -> Result<(), String> {
    if code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) {
        Ok(())
    } else {
        Err("a pairing code is six digits".to_string())
    }
}

/// A name the person gives a device: short plain text.
///
/// # Errors
/// A message for an empty, long or disguised name.
pub fn check_device_name_text(name: &str) -> Result<(), String> {
    kriyon_remote::text::check_shown_text(name, MAX_DEVICE_NAME)
        .map_err(|_| format!("a device name is 1 to {MAX_DEVICE_NAME} bytes of plain text"))
}

/// A QR code as a grid of modules, for the UI to draw.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrGrid {
    /// Modules per side.
    pub size: usize,
    /// `size * size` characters, row by row: `1` dark, `0` light.
    pub dark: String,
}

/// The QR code for a pairing invite's text. Only invites are drawn, so the
/// command can't be used to make arbitrary codes.
///
/// # Errors
/// For text that isn't a pairing invite.
pub fn qr_grid(text: &str) -> Result<QrGrid, String> {
    kriyon_remote::pairing::PairingInvite::from_qr_text(text)
        .map_err(|_| "not a pairing invite".to_string())?;
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M)
        .map_err(|e| e.to_string())?;
    let dark = code
        .to_colors()
        .into_iter()
        .map(|color| {
            if color == qrcode::Color::Dark {
                '1'
            } else {
                '0'
            }
        })
        .collect();
    Ok(QrGrid {
        size: code.width(),
        dark,
    })
}

/// The QR code to show for a pairing invite's text.
///
/// # Errors
/// For text that isn't a pairing invite.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn remote_pairing_qr(text: String) -> Result<QrGrid, String> {
    qr_grid(&text)
}

/// `invite` naming `relay`, the relay the host's endpoint was bound with,
/// when iroh hasn't reported it yet (it does once it has chosen its home
/// relay). A device reaches the host through it when no direct path works.
#[must_use]
pub fn invite_with_relay(
    invite: kriyon_remote::pairing::PairingInvite,
    relay: Option<&kriyon_remote_link::RelayAccess>,
) -> kriyon_remote::pairing::PairingInvite {
    let mut invite = invite;
    if invite.relay_url.is_none() {
        invite.relay_url = relay.map(|relay| relay.url.to_string());
    }
    invite
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_that_fails_at_launch_is_tried_a_few_more_times_each_wait_longer() {
        let minute = std::time::Duration::from_secs(60);
        let waits: Vec<_> = (1..=RESTORE_TRIES).map(restore_wait).collect();
        assert_eq!(
            waits,
            [
                Some(minute),
                Some(minute * 2),
                Some(minute * 4),
                Some(minute * 8),
                Some(minute * 16),
                // The sixth start failed too: no more are tried.
                None,
            ]
        );
    }

    #[test]
    fn a_pairings_fields_reach_the_window_in_camel_case() {
        fn json(value: &impl serde::Serialize) -> serde_json::Value {
            serde_json::to_value(value).expect("serializes")
        }
        assert_eq!(
            json(&PairingView::CodeWanted {
                role: RoleArg::Controller,
                device_name: "Phone".into(),
                expires_at_ms: 5,
                by_account: true,
            }),
            serde_json::json!({
                "state": "codeWanted",
                "role": "controller",
                "deviceName": "Phone",
                "expiresAtMs": 5,
                "byAccount": true,
            })
        );
        assert_eq!(
            json(&CodeResult::Wrong { tries_left: 2 }),
            serde_json::json!({ "outcome": "wrong", "triesLeft": 2 })
        );
        assert_eq!(
            json(&CodeResult::Paired {
                device_id: "ab".into(),
                name: "Phone".into(),
                role: RoleArg::Viewer,
            }),
            serde_json::json!({
                "outcome": "paired",
                "deviceId": "ab",
                "name": "Phone",
                "role": "viewer",
            })
        );
    }

    #[test]
    fn an_invite_names_the_relay_the_host_uses() {
        let invite = || kriyon_remote::pairing::PairingInvite {
            host_id: [2; 32],
            addrs: vec![],
            relay_url: None,
            secret: [7; 32],
        };
        let relay = kriyon_remote_link::RelayAccess {
            url: "https://relay.example.test/".parse().expect("url"),
            pass: "kp1.secret-to-the-relay".into(),
        };
        assert_eq!(invite_with_relay(invite(), None).relay_url, None);
        let named = invite_with_relay(invite(), Some(&relay));
        assert_eq!(
            named.relay_url.as_deref(),
            Some("https://relay.example.test/")
        );
        assert!(!named.to_qr_text().contains("kp1"), "never the pass");
        let reported = kriyon_remote::pairing::PairingInvite {
            relay_url: Some("https://other.example.test/".into()),
            ..invite()
        };
        assert_eq!(
            invite_with_relay(reported, Some(&relay))
                .relay_url
                .as_deref(),
            Some("https://other.example.test/"),
            "iroh's own report wins"
        );
    }

    fn invite_text() -> String {
        kriyon_remote::pairing::PairingInvite {
            host_id: [2; 32],
            addrs: vec!["192.168.1.20:41641".into()],
            relay_url: None,
            secret: [7; 32],
        }
        .to_qr_text()
    }

    #[test]
    fn an_invite_becomes_a_square_grid_of_modules() {
        let grid = qr_grid(&invite_text()).expect("a code");
        assert!(grid.size >= 21, "version 1 is 21 modules");
        assert_eq!(grid.dark.len(), grid.size * grid.size);
        assert!(grid.dark.bytes().all(|b| b == b'0' || b == b'1'));
        // The top-left finder pattern: its outer ring is dark.
        let at = |row: usize, col: usize| grid.dark.as_bytes()[row * grid.size + col];
        for i in 0..7 {
            assert_eq!(at(0, i), b'1');
            assert_eq!(at(i, 0), b'1');
            assert_eq!(at(6, i), b'1');
        }
        assert_eq!(at(1, 1), b'0');
    }

    #[test]
    fn only_a_pairing_invite_is_drawn() {
        assert!(qr_grid("https://example.com").is_err());
        assert!(qr_grid("").is_err());
    }

    #[test]
    fn a_device_id_that_isnt_one_is_refused_in_words() {
        assert_eq!(parse_device_id(&"ab".repeat(32)), Ok([0xab; 32]));
        assert_eq!(
            parse_device_id("AB"),
            Err("a device id is 64 lowercase hex digits".to_string())
        );
    }

    #[test]
    fn a_code_is_exactly_six_digits() {
        assert_eq!(check_code_text("012345"), Ok(()));
        for bad in ["", "12345", "1234567", "12345a", " 12345", "１２３４５６"] {
            assert!(check_code_text(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_device_name_is_short_plain_text() {
        assert_eq!(check_device_name_text("Work phone"), Ok(()));
        for bad in ["", "two\nlines", "a\u{202e}b", &"x".repeat(65)] {
            assert!(check_device_name_text(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_role_from_the_webview_is_one_of_two_words() {
        let parse = |json: &str| serde_json::from_str::<RoleArg>(json);
        assert_eq!(parse("\"viewer\"").ok(), Some(RoleArg::Viewer));
        assert_eq!(parse("\"controller\"").ok(), Some(RoleArg::Controller));
        assert!(parse("\"admin\"").is_err());
        assert!(parse("\"Controller\"").is_err());
    }
}

/// The switch's setting in the store; absent means off.
const SETTING: &str = "remoteAccess";
/// The UDP port remote access listens on, when the person chose one.
const PORT_SETTING: &str = "remoteAccessPort";

/// The event telling the UI a device took the pairing and its code is wanted.
pub const CODE_WANTED_EVENT: &str = "remote-pairing-code-wanted";

/// Paired devices as the host's accept loop asks for them: the store.
struct StoreDevices(tauri::AppHandle);

impl kriyon_remote_link::host::PairedDevices for StoreDevices {
    fn role(&self, device: &[u8; 32]) -> Option<Role> {
        use tauri::Manager as _;
        let store = self.0.state::<crate::StoreState>();
        let store = store.0.lock();
        // A store that can't answer admits nobody.
        store.paired_device_role(device).ok().flatten()
    }
}

/// The host's [Device key], made on first use, kept in this computer's
/// keychain (macOS), keyring (Linux) or Credential Manager (Windows).
pub(crate) fn device_key(app: &tauri::AppHandle) -> Result<[u8; 32], String> {
    // On Linux each keyring read is a D-Bus round trip, and the key never
    // changes once had: read it once per run.
    #[cfg(target_os = "linux")]
    static HAD: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    #[cfg(target_os = "linux")]
    if let Some(key) = HAD.get() {
        return Ok(*key);
    }
    let local_data = {
        use tauri::Manager as _;
        app.path().app_local_data_dir().ok()
    };
    let vault = crate::device_key::key_vault(&app.config().identifier, local_data.as_deref())
        .ok_or_else(|| {
            if cfg!(windows) {
                "this app has no local data folder for its key".to_string()
            } else {
                "remote access needs macOS, Linux or Windows for now".to_string()
            }
        })?;
    let key = kriyon_remote_link::keys::load_or_create(
        vault.as_ref(),
        kriyon_remote_link::endpoint::generate_secret_key,
    )
    .map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    let _ = HAD.set(key);
    Ok(key)
}

/// This computer's one endpoint, bound now if it isn't, with the device side
/// attached to it.
///
/// # Errors
/// Why the Device key or the endpoint couldn't be had.
pub(crate) async fn bound(app: &tauri::AppHandle) -> Result<crate::remote_endpoint::Bound, String> {
    use tauri::Manager as _;
    let secret_key = device_key(app)?;
    // The relay the person turned on, with this device's pass; used if the
    // endpoint binds now.
    let relay = app
        .state::<kriyon_relay_client::runtime::RelayRuntime>()
        .access()
        .await;
    app.state::<crate::remote_endpoint::RemoteEndpoint>()
        .want_relay(relay)
        .await;
    // A closed endpoint the device side still holds keeps the fixed port.
    app.state::<kriyon_remote_link::device_runtime::DeviceRuntime>()
        .let_go_if_closed()
        .await;
    let devices = app.clone();
    let bound = app
        .state::<crate::remote_endpoint::RemoteEndpoint>()
        .get(secret_key, move || {
            std::sync::Arc::new(StoreDevices(devices))
        })
        .await?;
    app.state::<kriyon_remote_link::device_runtime::DeviceRuntime>()
        .attach(bound.endpoint.clone())
        .await;
    Ok(bound)
}

/// Close the endpoint if neither side uses it: remote access is off and no
/// paired computer is connected to.
pub(crate) async fn release_endpoint_if_unused(app: &tauri::AppHandle) {
    use tauri::Manager as _;
    let unused = !app
        .state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
        .is_on()
        .await
        && !app
            .state::<kriyon_remote_link::device_runtime::DeviceRuntime>()
            .in_use()
            .await;
    app.state::<crate::remote_endpoint::RemoteEndpoint>()
        .close_if(unused)
        .await;
}

pub(crate) async fn turn_on(app: &tauri::AppHandle) -> Result<(), String> {
    use tauri::{Emitter as _, Manager as _};
    let host = bound(app).await?.host;
    // Whether links go direct is learned afresh each time it comes on.
    if let Some(serve) = app.try_state::<kriyon_remote_link::host_runtime::Serve>() {
        serve.watch_direct_links_again();
    }
    let emitter = app.clone();
    let releaser = app.clone();
    let recorder = app.clone();
    let setup = kriyon_remote_link::host_runtime::HostSetup {
        host,
        audit: std::sync::Arc::new(move |event| crate::remote_audit::record(&recorder, &event)),
        on_device_gone: std::sync::Arc::new(move |device| {
            let app = releaser.clone();
            tauri::async_runtime::spawn(async move {
                // Its link is gone, and with it where its sign-in ask would
                // be answered.
                app.state::<kriyon_relay_client::share::SharedSignIn>()
                    .forget(&device)
                    .await;
                release_everywhere(&app, device).await;
            });
        }),
        on_code_wanted: std::sync::Arc::new(move |device_name| {
            // An account pairing comes with no QR code on screen: Kriyon
            // comes forward to ask for the code (ADR-0067).
            crate::window_cmd::reveal_main_and_hide_tray(&emitter);
            let _ = emitter.emit(
                CODE_WANTED_EVENT,
                serde_json::json!({ "deviceName": device_name }),
            );
        }),
    };
    app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
        .turn_on(setup)
        .await?;
    // A new endpoint is up: a rebuild that failed before is not owed, and
    // would only drop the links this one is about to get.
    app.state::<kriyon_relay_client::keeper::PassKeeper>()
        .brought_back();
    Ok(())
}

/// Listen on the port the person chose, if they did: before anything binds.
pub fn restore_port(app: &tauri::AppHandle) {
    use tauri::Manager as _;
    let port = app
        .state::<crate::StoreState>()
        .0
        .lock()
        .load_layout(PORT_SETTING)
        .ok()
        .flatten()
        .and_then(|value| value.parse::<u16>().ok())
        .and_then(|port| kriyon_remote::routes::check_port(port).ok());
    if let Some(port) = port {
        app.state::<crate::remote_endpoint::RemoteEndpoint>()
            .set_port(port);
    }
}

/// Whether the person has remote access on: their saved setting, which
/// outlives an endpoint that failed to come up.
pub(crate) fn wanted_on(app: &tauri::AppHandle) -> bool {
    use tauri::Manager as _;
    app.state::<crate::StoreState>()
        .0
        .lock()
        .load_layout(SETTING)
        .ok()
        .flatten()
        .is_some_and(|value| value == "true")
}

/// How long after the first failed start at launch remote access is tried
/// again; each wait after is twice the one before.
const RESTORE_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// How many starts are tried at launch in all: about half an hour of
/// waits, enough for a network or a keychain that comes late. Then it is
/// left to the person: each try reads the device key, and a key the person
/// refused to unlock must not ask again for ever.
const RESTORE_TRIES: u32 = 6;

/// How long to wait after `failed` starts before the next, or `None` once
/// no more are tried.
fn restore_wait(failed: u32) -> Option<std::time::Duration> {
    (failed < RESTORE_TRIES).then(|| RESTORE_AGAIN_AFTER * 2_u32.pow(failed.saturating_sub(1)))
}

/// Bring remote access back up at launch if the person left it on. A start
/// that fails (the key locked away, no network yet) is tried again a few
/// times, each wait longer ([`restore_wait`]), until it is up or the person
/// turns it off.
pub fn restore(app: &tauri::AppHandle) {
    use tauri::Manager as _;
    if !wanted_on(app) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut failed = 0;
        loop {
            let keeper = app.state::<kriyon_relay_client::keeper::PassKeeper>();
            // In turn with the person's switch and the relay's rebuilds.
            let up = Box::pin(keeper.in_turn(async {
                let remote = app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>();
                if !wanted_on(&app) || remote.is_on().await {
                    return Ok(());
                }
                turn_on(&app).await
            }))
            .await;
            if let Err(why) = up {
                eprintln!("kriyon: remote access didn't come back up: {why}");
                failed += 1;
            } else {
                return;
            }
            let Some(wait) = restore_wait(failed) else {
                return;
            };
            tokio::time::sleep(wait).await;
        }
    });
}

/// [Remote access] as the settings show it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStatus {
    pub enabled: bool,
    /// The host's endpoint id while on.
    pub host_id: Option<String>,
    pub pairing: PairingView,
    /// How devices can reach this computer, while on.
    pub routes: Option<Routes>,
    /// The UDP port remote access listens on (the person's choice).
    pub port: u16,
    /// Windows Defender Firewall asks whether Kriyon may accept connections
    /// the first time it listens: the consent screen says so first.
    pub firewall_asks: bool,
}

/// The ways a device can reach this computer now (spec §2).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Routes {
    /// Its Tailscale addresses: devices on the same tailnet dial them.
    pub tailscale: Vec<String>,
    /// Bound with our relay.
    pub relay: bool,
    /// Why it isn't on the chosen port, if it isn't.
    pub port_note: Option<String>,
    /// Devices have reached this computer only through the relay for a
    /// while, where a firewall may be blocking direct links (Windows).
    pub direct_blocked: bool,
}

/// The pairing in progress.
#[derive(Debug, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "state"
)]
pub enum PairingView {
    Idle,
    Waiting {
        role: RoleArg,
        expires_at_ms: i64,
    },
    CodeWanted {
        role: RoleArg,
        device_name: String,
        expires_at_ms: i64,
        by_account: bool,
    },
    Expired,
    Burned,
}

/// Whether this platform's firewall asks before an app accepts connections
/// (Windows Defender Firewall; macOS asks for the local network itself).
const FIREWALL_ASKS: bool = cfg!(windows);

async fn status(app: &tauri::AppHandle) -> RemoteStatus {
    use kriyon_remote_link::host_runtime::PairingStatus;
    use tauri::Manager as _;
    let rt = app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>();
    let endpoint = app.state::<crate::remote_endpoint::RemoteEndpoint>();
    let pairing = match rt.pairing_status().await {
        PairingStatus::Idle => PairingView::Idle,
        PairingStatus::Waiting {
            role,
            expires_at_ms,
        } => PairingView::Waiting {
            role: role.into(),
            expires_at_ms,
        },
        PairingStatus::CodeWanted {
            role,
            device_name,
            expires_at_ms,
            by_account,
        } => PairingView::CodeWanted {
            role: role.into(),
            device_name,
            expires_at_ms,
            by_account,
        },
        PairingStatus::Expired => PairingView::Expired,
        PairingStatus::Burned => PairingView::Burned,
    };
    let enabled = rt.is_on().await;
    let routes = if enabled {
        Some(Routes {
            tailscale: kriyon_remote_link::invite::tailscale_ips()
                .await
                .iter()
                .map(ToString::to_string)
                .collect(),
            relay: endpoint.bound_relay().await.is_some(),
            port_note: endpoint.port_note(),
            // Said only where a firewall prompt is what likely blocks them.
            direct_blocked: FIREWALL_ASKS
                && app
                    .try_state::<kriyon_remote_link::host_runtime::Serve>()
                    .is_some_and(|serve| serve.direct_links_blocked()),
        })
    } else {
        None
    };
    RemoteStatus {
        enabled,
        host_id: rt.host_id().await.map(|id| hex(&id)),
        pairing,
        routes,
        port: endpoint.port(),
        firewall_asks: FIREWALL_ASKS,
    }
}

/// Where remote access stands.
///
/// # Errors
/// Never; `Result` for the command's async form.
#[tauri::command]
pub async fn remote_status(app: tauri::AppHandle) -> Result<RemoteStatus, String> {
    Ok(status(&app).await)
}

/// Listen on UDP `port` for remote access from now on, and remember it. An
/// endpoint up now comes back up on it. Devices paired before keep the old
/// port's addresses: they reach this computer only through the relay until
/// paired again.
///
/// # Errors
/// A port the system keeps, or the setting couldn't be saved.
#[tauri::command]
pub async fn remote_set_port(app: tauri::AppHandle, port: u16) -> Result<RemoteStatus, String> {
    use tauri::Manager as _;
    let port = kriyon_remote::routes::check_port(port)?;
    app.state::<crate::StoreState>()
        .0
        .lock()
        .save_layout(PORT_SETTING, &port.to_string())
        .map_err(|e| e.to_string())?;
    let endpoint = app.state::<crate::remote_endpoint::RemoteEndpoint>();
    let changed = endpoint.port() != port;
    endpoint.set_port(port);
    if changed && endpoint.is_bound().await {
        crate::relay_cmd::rebuild_in_turn(&app).await;
    }
    Ok(status(&app).await)
}

/// Turn remote access on (the host endpoint comes up) or off (no endpoint at
/// all), and remember it across launches.
///
/// # Errors
/// Why the endpoint couldn't come up, or the setting couldn't be saved.
#[tauri::command]
pub async fn remote_set_enabled(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<RemoteStatus, String> {
    use tauri::Manager as _;
    // In turn with the relay's rebuilds of the endpoint: one that is under
    // way finishes first, and the next sees this change whole, the setting
    // with it.
    let keeper = app.state::<kriyon_relay_client::keeper::PassKeeper>();
    Box::pin(keeper.in_turn(async {
        if enabled {
            turn_on(&app).await?;
        } else {
            app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
                .turn_off()
                .await;
            // Off means no endpoint, unless this computer is using
            // another one.
            release_endpoint_if_unused(&app).await;
        }
        app.state::<crate::StoreState>()
            .0
            .lock()
            .save_layout(SETTING, if enabled { "true" } else { "false" })
            .map_err(|e| e.to_string())
    }))
    .await?;
    Ok(status(&app).await)
}

/// Start pairing a device as `role`; returns the QR code's text.
///
/// # Errors
/// When remote access is off.
#[tauri::command]
pub async fn remote_start_pairing(
    rt: tauri::State<'_, kriyon_remote_link::host_runtime::RemoteRuntime>,
    endpoint: tauri::State<'_, crate::remote_endpoint::RemoteEndpoint>,
    role: RoleArg,
) -> Result<String, String> {
    let invite = rt.start_pairing(role.into()).await?;
    let relay = endpoint.bound_relay().await;
    Ok(invite_with_relay(invite, relay.as_ref()).to_qr_text())
}

/// Stop the pairing in progress.
///
/// # Errors
/// Never; `Result` for the command's async form.
#[tauri::command]
pub async fn remote_stop_pairing(
    rt: tauri::State<'_, kriyon_remote_link::host_runtime::RemoteRuntime>,
) -> Result<(), String> {
    rt.stop_pairing().await;
    Ok(())
}

/// What typing a code did, for the UI.
#[derive(Debug, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "outcome"
)]
pub enum CodeResult {
    Paired {
        device_id: String,
        name: String,
        role: RoleArg,
    },
    Wrong {
        tries_left: u32,
    },
    Burned,
    NoAttempt,
}

/// The person typed the code the device shows.
///
/// # Errors
/// For text that isn't six digits, or when the device can't be told.
#[tauri::command]
pub async fn remote_enter_code(app: tauri::AppHandle, code: String) -> Result<CodeResult, String> {
    use kriyon_remote_link::host_runtime::CodeOutcome;
    use tauri::Manager as _;
    check_code_text(&code)?;
    let store_app = app.clone();
    let now_ms = kriyon_remote_link::host_runtime::now_ms();
    let outcome = app
        .state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
        .enter_code(
            &code,
            &kriyon_core::host::computer_name(),
            move |device, name, role| {
                let store = store_app.state::<crate::StoreState>();
                let row = crate::store::PairedDeviceRow {
                    endpoint_id: device,
                    name: name.to_string(),
                    role,
                    paired_at: now_ms,
                };
                let kept = store.0.lock().add_paired_device(&row);
                if let Err(e) = &kept {
                    eprintln!("kriyon: couldn't keep the paired device: {e}");
                }
                // Paired again: an earlier removal no longer stands.
                if kept.is_ok() {
                    store_app
                        .state::<crate::AppState>()
                        .writers
                        .unrevoke(&device);
                }
                kept.is_ok()
            },
        )
        .await?;
    Ok(match outcome {
        CodeOutcome::Paired { device, name, role } => CodeResult::Paired {
            device_id: hex(&device),
            name,
            role: role.into(),
        },
        CodeOutcome::Wrong { tries_left } => CodeResult::Wrong { tries_left },
        CodeOutcome::Burned => CodeResult::Burned,
        CodeOutcome::NoAttempt => CodeResult::NoAttempt,
    })
}

/// A paired device, for the UI.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub role: RoleArg,
    pub paired_at: i64,
}

/// Every paired device.
///
/// # Errors
/// When the store can't be read.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn remote_devices(
    store: tauri::State<'_, crate::StoreState>,
) -> Result<Vec<DeviceView>, String> {
    let rows = store.0.lock().paired_devices().map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|row| DeviceView {
            id: hex(&row.endpoint_id),
            name: row.name,
            role: row.role.into(),
            paired_at: row.paired_at,
        })
        .collect())
}

/// Rename a paired device.
///
/// # Errors
/// For a bad id or name, an unknown device, or a store failure.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn remote_rename_device(
    app: tauri::AppHandle,
    store: tauri::State<'_, crate::StoreState>,
    id: String,
    name: String,
) -> Result<(), String> {
    let id = parse_device_id(&id)?;
    check_device_name_text(&name)?;
    if store
        .0
        .lock()
        .rename_paired_device(&id, &name)
        .map_err(|e| e.to_string())?
    {
        crate::remote_audit::record(&app, &AuditEvent::DeviceRenamed { device: id, name });
        Ok(())
    } else {
        Err("no such device".to_string())
    }
}

/// Remove a paired device, in the spec's order (§4): every check refuses
/// it from now on (even on a connection still open), it is forgotten, its
/// connection closes, and control it held goes back to the host.
///
/// # Errors
/// For a bad id, an unknown device, or a store failure.
#[tauri::command]
pub async fn remote_remove_device(app: tauri::AppHandle, id: String) -> Result<(), String> {
    use tauri::Manager as _;
    let id = parse_device_id(&id)?;
    let writers = &app.state::<crate::AppState>().writers;
    writers.revoke(id, crate::session_writer::Revoked::Removed);
    // A removed device's sign-in ask is never answered.
    app.state::<kriyon_relay_client::share::SharedSignIn>()
        .forget(&id)
        .await;
    let removed = app
        .state::<crate::StoreState>()
        .0
        .lock()
        .remove_paired_device(&id);
    match removed {
        Ok(true) => {}
        // Nothing removed: the device stands as it was.
        Ok(false) => {
            writers.unrevoke(&id);
            return Err("no such device".to_string());
        }
        Err(e) => {
            writers.unrevoke(&id);
            return Err(e.to_string());
        }
    }
    crate::remote_audit::record(&app, &AuditEvent::DeviceRemoved { device: id });
    app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
        .cut_off(&id)
        .await;
    release_everywhere(&app, id).await;
    Ok(())
}

/// Give back typing control, and the host's size, on every session `device`
/// held (spec sections 4 and 5: it left, was removed or became a Viewer). On
/// the blocking pool: it may resize several sessions.
async fn release_everywhere(app: &tauri::AppHandle, device: [u8; 32]) {
    let app = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager as _;
        let state = app.state::<crate::AppState>();
        let engines = crate::session_registry::live_engines(&state);
        state.writers.release_device(&device, &engines);
    })
    .await;
}

/// Change a paired device's role. Its connections close so it comes back
/// with the new role.
///
/// # Errors
/// For a bad id, an unknown device, or a store failure.
#[tauri::command]
pub async fn remote_set_device_role(
    app: tauri::AppHandle,
    id: String,
    role: RoleArg,
) -> Result<(), String> {
    use tauri::Manager as _;
    let id = parse_device_id(&id)?;
    let writers = &app.state::<crate::AppState>().writers;
    // Made a Viewer: every check sees it at once, before its connection
    // closes (spec §4). Made a Controller: its next connection is.
    let viewer = role == RoleArg::Viewer;
    if viewer {
        writers.revoke(
            id,
            crate::session_writer::Revoked::Demoted(kriyon_remote::message::Role::Viewer),
        );
    }
    let changed = app
        .state::<crate::StoreState>()
        .0
        .lock()
        .set_paired_device_role(&id, role.into());
    // Nothing changed: a demotion that didn't happen doesn't stand.
    if viewer && !matches!(changed, Ok(true)) {
        writers.unrevoke(&id);
    }
    match changed {
        Ok(true) => {}
        Ok(false) => return Err("no such device".to_string()),
        Err(e) => return Err(e.to_string()),
    }
    if !viewer {
        writers.unrevoke(&id);
    }
    crate::remote_audit::record(
        &app,
        &AuditEvent::RoleChanged {
            device: id,
            role: role.into(),
        },
    );
    app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
        .reconnect(&id)
        .await;
    if viewer {
        // A Viewer may not ask to be signed in: its ask goes unanswered.
        app.state::<kriyon_relay_client::share::SharedSignIn>()
            .forget(&id)
            .await;
        release_everywhere(&app, id).await;
    }
    Ok(())
}
