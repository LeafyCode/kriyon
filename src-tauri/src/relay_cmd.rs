//! Our relay in the app: the settings' commands, and this computer's one
//! endpoint as the [`PassKeeper`] rebuilds it with a new pass. When to renew
//! and rebuild is `kriyon_relay_client::keeper`'s, shared with the phone;
//! this is glue.

use std::sync::Arc;

use kriyon_relay_client::keeper::{now_s, InUse, PassKeeper, Rebind, CHECK_EVERY};
use kriyon_remote::audit::{AuditEvent, SignInEnd};
use kriyon_remote_link::RelayAccess;
use serde::Serialize;
use tauri::{Emitter as _, Manager as _};
use tauri_plugin_opener::OpenerExt as _;

use crate::remote_endpoint::{Bound, RemoteEndpoint};
use kriyon_relay_client::api::RelayStatus;
use kriyon_relay_client::runtime::{RelayRuntime, RelayView, SignInView, ThisDevice};
use kriyon_relay_client::share::{SharedSignIn, SignInAskView};

/// Sent when the relay's state changed, for the settings to read it again.
pub const RELAY_CHANGED_EVENT: &str = "relay-changed";

/// This computer as the relay account knows it.
fn this_device(app: &tauri::AppHandle) -> Result<ThisDevice, String> {
    let secret = crate::remote_cmd::device_key(app)?;
    let id = kriyon_remote_link::endpoint::public_id(&secret);
    Ok(ThisDevice {
        key_hex: kriyon_remote::message::hex(&id),
        name: kriyon_core::host::computer_name(),
        platform: if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(target_os = "windows") {
            "windows"
        } else {
            "linux"
        },
    })
}

fn changed(app: &tauri::AppHandle) {
    let _ = app.emit(RELAY_CHANGED_EVENT, ());
}

/// This computer's endpoint as the keeper rebuilds it.
struct AppEndpoint(tauri::AppHandle);

impl Rebind for AppEndpoint {
    fn relay(&self) -> &RelayRuntime {
        self.0.state::<RelayRuntime>().inner()
    }

    fn this_device(&self) -> Option<ThisDevice> {
        this_device(&self.0).ok()
    }

    async fn want(&self, relay: Option<(RelayAccess, u64)>) -> InUse {
        let endpoint = self.0.state::<RemoteEndpoint>();
        let expires_s = endpoint.bound_relay_expires().await;
        InUse {
            stale: endpoint.want_relay(relay).await,
            expires_s,
        }
    }

    /// Nothing would notice the endpoint going: no remote device has a
    /// session open, no pairing waits for its code, and this computer has
    /// no other computer open.
    async fn quiet(&self) -> bool {
        use kriyon_remote_link::host_runtime::PairingStatus;
        let app = &self.0;
        let watched = app
            .try_state::<kriyon_remote_link::host_runtime::Serve>()
            .is_some_and(|serve| !serve.onlooked_sessions().is_empty());
        let pairing = !matches!(
            app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
                .pairing_status()
                .await,
            PairingStatus::Idle
        );
        !watched
            && !pairing
            && !app
                .state::<kriyon_remote_link::device_runtime::DeviceRuntime>()
                .in_use()
                .await
    }

    /// Close the endpoint and bring it back with the relay it wants (as
    /// [`Rebind::want`] gave it to the [`RemoteEndpoint`], which binds with
    /// it). Remote access comes back up if the person has it on (their
    /// setting, not what is up now: a rebuild that failed left it down), and
    /// this computer's links to others come back on the new endpoint. The
    /// keeper runs this in turn with the person's own switch.
    async fn rebind(&self, _relay: Option<(RelayAccess, u64)>) -> Result<(), String> {
        let app = &self.0;
        // Said first, so the off and on that follow read as what they are.
        crate::remote_audit::record(app, &AuditEvent::EndpointRebuilt);
        app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
            .turn_off()
            .await;
        app.state::<RemoteEndpoint>().close_if(true).await;
        if crate::remote_cmd::wanted_on(app) {
            crate::remote_cmd::turn_on(app).await?;
        } else if app
            .state::<kriyon_remote_link::device_runtime::DeviceRuntime>()
            .in_use()
            .await
        {
            // Hosting is off, but the links to other computers went with
            // the endpoint: binding again attaches them to the new one.
            crate::remote_cmd::bound(app).await?;
        }
        Ok(())
    }

    fn changed(&self) {
        changed(&self.0);
    }
}

/// Rebuild the endpoint now (a new port), in turn with the relay's own
/// rebuilds.
pub(crate) async fn rebuild_in_turn(app: &tauri::AppHandle) {
    let keeper = app.state::<PassKeeper>();
    if let Err(why) = keeper.rebind_in_turn(&AppEndpoint(app.clone())).await {
        eprintln!("kriyon: remote access didn't come back up on the new port: {why}");
    }
}

/// This computer's relay account, asked fresh each time whether it lists a
/// device ([Account pairing], ADR-0067).
struct AccountOfThisComputer(tauri::AppHandle);

impl kriyon_remote_link::host::AccountDevices for AccountOfThisComputer {
    fn lists(
        &self,
        device: [u8; 32],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>> {
        let app = self.0.clone();
        Box::pin(async move {
            let key = kriyon_remote::message::hex(&device);
            app.state::<RelayRuntime>()
                .account()
                .await
                .is_ok_and(|status| status.devices.iter().any(|one| one.device_key == key))
        })
    }
}

/// Let devices on this computer's relay account ask to pair through it
/// while signed in with the relay on; only QR pairing otherwise.
async fn sync_account_pairing(app: &tauri::AppHandle) {
    let view = app.state::<RelayRuntime>().view().await;
    let account = (view.signed_in && view.on).then(|| {
        Arc::new(AccountOfThisComputer(app.clone()))
            as Arc<dyn kriyon_remote_link::host::AccountDevices>
    });
    app.state::<kriyon_remote_link::host_runtime::RemoteRuntime>()
        .allow_account_pairing(account)
        .await;
}

/// Put the relay as it stands to use now: the person changed it.
async fn apply_now(app: &tauri::AppHandle) {
    sync_account_pairing(app).await;
    let keeper = app.state::<PassKeeper>();
    if let Err(why) = keeper.apply(now_s(), &AppEndpoint(app.clone()), true).await {
        eprintln!("kriyon: remote access didn't come back up with the new relay pass: {why}");
        changed(app);
    }
}

/// Set the relay up at launch: watch each endpoint bound with it, and check
/// the pass every [`CHECK_EVERY`].
pub fn install(app: &tauri::AppHandle) {
    let watcher = app.clone();
    app.state::<RemoteEndpoint>()
        .on_bind(Arc::new(move |bound: &Bound| {
            if bound.relay.is_some() {
                let app = watcher.clone();
                let endpoint = bound.endpoint.clone();
                tauri::async_runtime::spawn(async move {
                    let rebind = AppEndpoint(app.clone());
                    app.state::<PassKeeper>().watch(&endpoint, &rebind).await;
                });
            }
        }));
    if app.state::<RelayRuntime>().subscriptions_url().is_none() {
        return;
    }
    let checker = app.clone();
    tauri::async_runtime::spawn(async move {
        sync_account_pairing(&checker).await;
        let rebind = AppEndpoint(checker.clone());
        loop {
            checker.state::<PassKeeper>().check(now_s(), &rebind).await;
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// Where our relay stands.
///
/// # Errors
/// Never; `Result` for the command's async form.
#[tauri::command]
pub async fn relay_view(relay: tauri::State<'_, RelayRuntime>) -> Result<RelayView, String> {
    Ok(relay.view().await)
}

/// Start a [Device sign-in]: shows the code, opens the sign-in page, and
/// waits for approval in the background (`relay-changed` when it ends). Once
/// approved, the relay is set up and on (ADR-0067) and Kriyon comes to the
/// front.
///
/// # Errors
/// Without a relay, or when the API refuses or can't be reached.
#[tauri::command]
pub async fn relay_sign_in(app: tauri::AppHandle) -> Result<SignInView, String> {
    let device = this_device(&app)?;
    let view = app.state::<RelayRuntime>().start_sign_in().await?;
    crate::remote_audit::record(&app, &AuditEvent::RelaySignInStarted);
    if let Err(e) = open_sign_in_page(&app, &view) {
        eprintln!("kriyon: {e}");
    }
    let waiter = app.clone();
    let code = view.device_code().to_string();
    tauri::async_runtime::spawn(async move {
        let approved = waiter
            .state::<RelayRuntime>()
            .wait_for_sign_in(&device, &code)
            .await;
        let end = if approved {
            SignInEnd::Approved
        } else {
            SignInEnd::Failed
        };
        crate::remote_audit::record(&waiter, &AuditEvent::RelaySignIn { end });
        if approved {
            // The person approved in the browser: back to Kriyon, where
            // the relay now shows as set up.
            crate::window_cmd::reveal_main_and_hide_tray(&waiter);
            apply_now(&waiter).await;
        }
        changed(&waiter);
    });
    Ok(view)
}

/// Open `view`'s sign-in page, its code filled in. Only a web page: the
/// address came from the API.
fn open_sign_in_page(app: &tauri::AppHandle, view: &SignInView) -> Result<(), String> {
    let page = &view.verification_uri_complete;
    if !kriyon_remote::relay::page_allowed(page) {
        return Err("the sign-in page isn't a plain https page: not opened".into());
    }
    app.opener()
        .open_url(page, None::<&str>)
        .map_err(|e| format!("can't open the sign-in page: {e}"))
}

/// Open the sign-in page of the sign-in in progress again (the person closed
/// the tab). The page is the one Rust holds; nothing comes from the webview.
///
/// # Errors
/// No sign-in in progress, or the browser can't be opened.
#[tauri::command]
pub async fn relay_open_sign_in_page(app: tauri::AppHandle) -> Result<(), String> {
    let view = app.state::<RelayRuntime>().view().await;
    let sign_in = view.sign_in.ok_or("No sign-in in progress")?;
    open_sign_in_page(&app, &sign_in)
}

/// Stop the sign-in in progress.
///
/// # Errors
/// Never; `Result` for the command's async form.
#[tauri::command]
pub async fn relay_cancel_sign_in(relay: tauri::State<'_, RelayRuntime>) -> Result<(), String> {
    relay.cancel_sign_in().await;
    Ok(())
}

/// Sign out of the relay account on this computer; the relay goes off.
///
/// # Errors
/// Why the keychain couldn't be written.
#[tauri::command]
pub async fn relay_sign_out(app: tauri::AppHandle) -> Result<RelayView, String> {
    let relay = app.state::<RelayRuntime>();
    relay.sign_out().await?;
    crate::remote_audit::record(&app, &AuditEvent::RelaySignedOut);
    apply_now(&app).await;
    Ok(relay.view().await)
}

/// Turn our relay on (this device's pass is fetched) or off; the endpoint
/// is rebuilt to use it at once.
///
/// # Errors
/// Not signed in, or the API refused (in the contract's words).
#[tauri::command]
pub async fn relay_set_enabled(app: tauri::AppHandle, enabled: bool) -> Result<RelayView, String> {
    let device = this_device(&app)?;
    let relay = app.state::<RelayRuntime>();
    relay.set_on(enabled, &device).await?;
    apply_now(&app).await;
    Ok(relay.view().await)
}

/// The relay account as the settings show it.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayAccountView {
    #[serde(flatten)]
    status: RelayStatus,
    /// Whether the account may use the relay now, so the settings never judge
    /// the subscription's state themselves.
    may_use: bool,
}

/// The relay account's subscription and devices.
///
/// # Errors
/// Not signed in, or the API refused or can't be reached.
#[tauri::command]
pub async fn relay_account(
    relay: tauri::State<'_, RelayRuntime>,
) -> Result<RelayAccountView, String> {
    let status = relay.account().await?;
    Ok(RelayAccountView {
        may_use: status.refusal().is_none(),
        status,
    })
}

/// Remove a device from the relay account. It stops using our relay; it
/// stays paired.
///
/// # Errors
/// Not signed in, the id isn't one, or the API refused.
#[tauri::command]
pub async fn relay_remove_device(
    app: tauri::AppHandle,
    relay: tauri::State<'_, RelayRuntime>,
    device_id: String,
) -> Result<(), String> {
    relay.remove_device(&device_id).await?;
    crate::remote_audit::record(&app, &AuditEvent::RelayDeviceRemoved);
    Ok(())
}

/// This computer's device key, as the relay account's device list shows
/// it, so the settings can mark "this computer".
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThisDeviceView {
    pub device_key: String,
}

/// This computer's device key.
///
/// # Errors
/// Why the device key couldn't be had.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn relay_this_device(app: tauri::AppHandle) -> Result<ThisDeviceView, String> {
    Ok(ThisDeviceView {
        device_key: this_device(&app)?.key_hex,
    })
}

/// Open the website's subscriptions page.
///
/// # Errors
/// Without a relay, or when the browser can't be opened.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn relay_open_subscriptions(
    app: tauri::AppHandle,
    relay: tauri::State<'_, RelayRuntime>,
) -> Result<(), String> {
    let url = relay.subscriptions_url().ok_or("This build has no relay")?;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}

/// Told when a paired device asks to be signed in to our relay with this
/// computer's account ([Shared sign-in], ADR-0067); the payload is what to
/// show (`SignInAskView`).
pub const RELAY_SIGN_IN_ASK_EVENT: &str = "relay-sign-in-ask";

/// A paired Controller asked for a [Shared sign-in]: hold it for the person
/// and bring Kriyon forward to ask them (or answer at once when signed out).
pub(crate) fn sign_in_asked(
    app: &tauri::AppHandle,
    device: [u8; 32],
    user_code: String,
    reply: kriyon_remote_link::host_runtime::SignInReply,
) {
    let name = app
        .state::<crate::StoreState>()
        .0
        .lock()
        .paired_devices()
        .ok()
        .and_then(|rows| rows.into_iter().find(|row| row.endpoint_id == device))
        .map_or_else(|| "A paired device".to_string(), |row| row.name);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let shown = app
            .state::<SharedSignIn>()
            .ask(&app.state::<RelayRuntime>(), device, name, user_code, reply)
            .await;
        if let Some(view) = shown {
            crate::window_cmd::reveal_main_and_hide_tray(&app);
            let _ = app.emit(RELAY_SIGN_IN_ASK_EVENT, view);
        }
    });
}

/// The [Shared sign-in] waiting for the person, if any (for a window that
/// opened after it was asked).
///
/// # Errors
/// Never; `Result` for the command's async form.
#[tauri::command]
pub async fn relay_sign_in_ask_waiting(
    share: tauri::State<'_, SharedSignIn>,
) -> Result<Option<SignInAskView>, String> {
    Ok(share.waiting().await)
}

/// The person's answer to the [Shared sign-in] they were shown, named by
/// the code it showed: yes approves that code with this computer's account,
/// if the device is still a paired Controller. Returns how it ended, in
/// plain words.
///
/// # Errors
/// The code isn't one, or that ask is no longer the one waiting.
#[tauri::command]
pub async fn relay_answer_sign_in_ask(
    app: tauri::AppHandle,
    user_code: String,
    yes: bool,
) -> Result<String, String> {
    use kriyon_remote::message::Role;
    if !kriyon_remote::authorize::sign_in_code_ok(&user_code) {
        return Err("That isn't a sign-in code".to_string());
    }
    let store = app.clone();
    let end = app
        .state::<SharedSignIn>()
        .answer(
            &app.state::<RelayRuntime>(),
            &user_code,
            yes,
            move |device| {
                let role = store
                    .state::<crate::StoreState>()
                    .0
                    .lock()
                    .paired_device_role(device);
                matches!(role, Ok(Some(Role::Controller)))
            },
        )
        .await
        .ok_or("That sign-in is no longer waiting. Ask again from the device")?;
    changed(&app);
    Ok(end.words().to_string())
}
