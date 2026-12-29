//! Our relay client against a real `BisBig` API and relay (a developer's own,
//! or a staging one), for a developer to run by hand. Off by default: it
//! needs an API, a subscribed test account and a way to sign in, none of
//! which CI has. Nothing here names a real address; they come from the
//! environment.
//!
//! Run with:
//!
//! ```text
//! KRIYON_RELAY_LIVE_API=<API base> \
//! KRIYON_RELAY_LIVE_TOKEN=<an access token from a device sign-in> \
//! cargo test -p kriyon-relay-client --test live_api -- --ignored --test-threads=1
//! ```
//!
//! Instead of a token, `KRIYON_RELAY_LIVE_APPROVE` may name a script that
//! looks up and approves a sign-in code: `<script> <user code> [email]
//! [password]` (a local API's helper). `KRIYON_RELAY_LIVE_FREE` names an account with no
//! active subscription, as `email:password`, and needs the script; or
//! `KRIYON_RELAY_LIVE_FREE_TOKEN` is that account's token.
//! `KRIYON_RELAY_LIVE_BLOCKED_TOKEN` is the token of a subscribed account the
//! relay's operator bans while the ban test waits (it prints when).
//!
//! Every test registers fresh device keys and removes them at the end, so the
//! account's devices are left as they were. The relay tests reach the relay
//! named in the pass reply; a removed device is dropped by it within about a
//! minute, so that test waits up to two.
//!
//! Removing a device also ends the sign-in it last registered or fetched a
//! pass with. So the sign-in above (the token, or the script's) only reads,
//! approves and removes; the other tests sign their devices in with a new one,
//! which it approves the way a computer signs a phone in. `BisBig` limits such
//! approvals per network address: past that a test waits. The free and the
//! blocked account's tokens are each used for that account's one device, so a
//! run spends them.

use std::process::Command;
use std::time::Duration;

use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayConfig, RelayMode, RelayUrl, SecretKey, TransportAddr};
use kriyon_relay_client::api::{ApiError, DeviceCode, PassReply, RelayApi, DESKTOP_CLIENT_ID};
use kriyon_remote::message::hex;
use kriyon_remote::relay::{parse_utc, ApiRefusal, RelayAction, SignInPoll};
use kriyon_remote_link::endpoint::{bind, generate_secret_key, public_id, LinkConfig};
use kriyon_remote_link::RelayAccess;

/// What the two test devices speak: nothing of the app's.
const ALPN_TEST: &[u8] = b"kriyon/live-test/1";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Sign in by device code, approving the code with the helper as `account`
/// (`None`: the helper's default, subscribed account).
async fn sign_in(base: &str, approve: &str, account: Option<(&str, &str)>) -> String {
    let api = RelayApi::new(base, DESKTOP_CLIENT_ID).expect("client");
    let code = api.device_code().await.expect("device code");
    assert_eq!(code.user_code.len(), 8, "an 8-letter user code");
    assert!(code.interval >= 1);

    let mut cmd = Command::new(approve);
    cmd.arg(&code.user_code);
    if let Some((email, password)) = account {
        cmd.arg(email).arg(password);
    }
    let out = cmd.output().expect("run the approval helper");
    assert!(out.status.success(), "approval helper failed: {out:?}");

    poll_for_token(&api, &code.device_code, code.interval).await
}

/// The access token of an approved sign-in.
async fn poll_for_token(api: &RelayApi, device_code: &str, interval_s: u64) -> String {
    let mut wait = Duration::from_secs(interval_s);
    for _ in 0..20 {
        tokio::time::sleep(wait).await;
        match api.poll(device_code).await.expect("poll") {
            SignInPoll::Token(token) => return token,
            SignInPoll::Pending => {}
            SignInPoll::SlowDown => wait += Duration::from_secs(5),
            other => panic!("sign-in ended: {other:?}"),
        }
    }
    panic!("never signed in");
}

/// The helper's sign-in, made once a run: each look-up of a code counts
/// towards `BisBig`'s limit.
static SCRIPT_TOKEN: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();

/// The API base and the subscribed account, signed in by token or by the
/// helper; none (the test is skipped) when neither is set.
async fn subscribed() -> Option<(String, RelayApi)> {
    let Some(base) = env("KRIYON_RELAY_LIVE_API") else {
        eprintln!("skipped: KRIYON_RELAY_LIVE_API not set");
        return None;
    };
    if let Some(token) = env("KRIYON_RELAY_LIVE_TOKEN") {
        let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
            .expect("client")
            .signed_in(&token);
        return Some((base, api));
    }
    let Some(approve) = env("KRIYON_RELAY_LIVE_APPROVE") else {
        eprintln!("skipped: neither KRIYON_RELAY_LIVE_TOKEN nor _APPROVE set");
        return None;
    };
    let token = SCRIPT_TOKEN
        .get_or_init(|| sign_in(&base, &approve, None))
        .await;
    let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
        .expect("client")
        .signed_in(token);
    Some((base, api))
}

/// A code for a new sign-in, approved by `keeper`.
async fn approved_code(base: &str, keeper: &RelayApi, client_id: &'static str) -> DeviceCode {
    let api = RelayApi::new(base, client_id).expect("client");
    for _ in 0..12 {
        let code = api.device_code().await.expect("device code");
        match keeper.approve(&code.user_code).await {
            Ok(()) => return code,
            Err(ApiError::Refused(ApiRefusal::RateLimited, _)) => {
                eprintln!("too many approvals for now: waiting a minute");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Err(error) => panic!("not approved: {error:?}"),
        }
    }
    panic!("no approval went through");
}

/// The sign-in that the approved `code` gives.
async fn redeem(base: &str, client_id: &'static str, code: &DeviceCode) -> RelayApi {
    let api = RelayApi::new(base, client_id).expect("client");
    let token = poll_for_token(&api, &code.device_code, code.interval).await;
    api.signed_in(&token)
}

/// A new sign-in to `keeper`'s account, for a test's own devices.
async fn new_sign_in(base: &str, keeper: &RelayApi) -> RelayApi {
    let code = approved_code(base, keeper, DESKTOP_CLIENT_ID).await;
    redeem(base, DESKTOP_CLIENT_ID, &code).await
}

/// The account with no active subscription, by token or by the helper.
async fn free_account(base: &str) -> Option<RelayApi> {
    if let Some(token) = env("KRIYON_RELAY_LIVE_FREE_TOKEN") {
        return Some(
            RelayApi::new(base, DESKTOP_CLIENT_ID)
                .expect("client")
                .signed_in(&token),
        );
    }
    let free = env("KRIYON_RELAY_LIVE_FREE")?;
    let approve = env("KRIYON_RELAY_LIVE_APPROVE")?;
    let (email, password) = free.split_once(':').expect("email:password");
    let token = sign_in(base, &approve, Some((email, password))).await;
    Some(
        RelayApi::new(base, DESKTOP_CLIENT_ID)
            .expect("client")
            .signed_in(&token),
    )
}

fn refused(result: Result<impl std::fmt::Debug, ApiError>) -> ApiRefusal {
    match result {
        Err(ApiError::Refused(why, _)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Whether the API turned a removed device away: as removed, or (when the
/// removal ended the sign-in it used) as signed out. See the file's header.
fn removed_or_signed_out(result: Result<impl std::fmt::Debug, ApiError>) -> bool {
    matches!(
        refused(result),
        ApiRefusal::DeviceRemoved | ApiRefusal::SignedOut
    )
}

/// A test device: a fresh device key, registered under the account.
struct Device {
    secret: [u8; 32],
    key: String,
    id: String,
}

async fn register(api: &RelayApi, name: &str) -> Device {
    let secret = generate_secret_key();
    let key = hex(&public_id(&secret));
    let device = api.register(&key, name, "macos").await.expect("register");
    assert_eq!(device.device_key, key);
    Device {
        secret,
        key,
        id: device.device_id,
    }
}

async fn remove(api: &RelayApi, devices: &[&Device]) {
    for device in devices {
        api.remove_device(&device.id).await.expect("remove");
    }
}

fn relay_url(pass: &PassReply) -> RelayUrl {
    pass.relay_url.parse().expect("the pass names a relay url")
}

/// An endpoint the app's way (`bind`), with `pass` for its relay.
async fn app_endpoint(device: &Device, pass: &PassReply) -> Endpoint {
    let mut config = LinkConfig::new(device.secret);
    config.relay = Some(RelayAccess {
        url: relay_url(pass),
        pass: pass.pass.clone(),
    });
    bind(&config, vec![ALPN_TEST.to_vec()])
        .await
        .expect("binds")
}

/// An endpoint with no UDP and no LAN at all: it reaches others only through
/// the relay at `url`, with `pass` (none: no pass sent).
async fn relay_only(secret: [u8; 32], url: &RelayUrl, pass: Option<&str>) -> Endpoint {
    let relay = RelayConfig::from(url.clone());
    let relay = match pass {
        Some(pass) => relay.with_auth_token(pass.to_string()),
        None => relay,
    };
    Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&secret))
        .alpns(vec![ALPN_TEST.to_vec()])
        .relay_mode(RelayMode::Custom(relay.into()))
        .clear_ip_transports()
        .bind()
        .await
        .expect("binds")
}

/// What the relay says of `endpoint`, as the apps read it, once it says
/// something: connected, or the action its refusal calls for.
async fn relay_word(endpoint: &Endpoint, within: Duration) -> Result<(), RelayAction> {
    use iroh::Watcher as _;
    let mut status = endpoint.home_relay_status();
    tokio::time::timeout(within, async {
        loop {
            let relays = status.get();
            for one in &relays {
                let error = one.last_error().map(|e| format!("{e:#}"));
                if let Some(action) =
                    RelayAction::from_status(one.auth_denied_reason(), error.as_deref())
                {
                    return Err(action);
                }
                if one.is_connected() {
                    return Ok(());
                }
            }
            status.updated().await.expect("the endpoint is open");
        }
    })
    .await
    .expect("the relay said something in time")
}

/// The relay's refusal for `endpoint`, once it gives one within `within`.
async fn relay_refusal(endpoint: &Endpoint, within: Duration) -> RelayAction {
    use iroh::Watcher as _;
    let mut status = endpoint.home_relay_status();
    tokio::time::timeout(within, async {
        loop {
            let relays = status.get();
            let action = relays.iter().find_map(|one| {
                let error = one.last_error().map(|e| format!("{e:#}"));
                RelayAction::from_status(one.auth_denied_reason(), error.as_deref())
            });
            if let Some(action) = action {
                return action;
            }
            for one in &relays {
                eprintln!(
                    "relay: connected {} reason {:?} error {:?}",
                    one.is_connected(),
                    one.auth_denied_reason(),
                    one.last_error().map(|e| format!("{e:#}"))
                );
            }
            status.updated().await.expect("the endpoint is open");
        }
    })
    .await
    .expect("the relay refused in time")
}

/// `host` answers one stream on [`ALPN_TEST`] with what it read, reversed.
fn echo(host: &Endpoint) -> tokio::task::JoinHandle<()> {
    let host = host.clone();
    tokio::spawn(async move {
        let incoming = host.accept().await.expect("a connection");
        let connection = incoming.await.expect("accepted");
        let (mut send, mut recv) = connection.accept_bi().await.expect("a stream");
        let mut got = recv.read_to_end(1024).await.expect("read");
        got.reverse();
        send.write_all(&got).await.expect("write");
        send.finish().expect("finish");
        connection.closed().await;
    })
}

/// Dial `host_id` through the relay at `url` alone, send `ping`, and check the
/// answer and that the path is the relay's.
async fn ping_through(phone: &Endpoint, host_id: [u8; 32], url: &RelayUrl) {
    let to = EndpointAddr::from_parts(
        iroh::PublicKey::from_bytes(&host_id).expect("a key"),
        [TransportAddr::Relay(url.clone())],
    );
    let connection = tokio::time::timeout(Duration::from_secs(20), phone.connect(to, ALPN_TEST))
        .await
        .expect("connected in time")
        .expect("connects");
    let (mut send, mut recv) = connection.open_bi().await.expect("a stream");
    send.write_all(b"ping").await.expect("write");
    send.finish().expect("finish");
    let back = recv.read_to_end(1024).await.expect("read");
    assert_eq!(back, b"gnip");
    let paths = connection.paths();
    let selected = paths
        .iter()
        .find(iroh::endpoint::Path::is_selected)
        .expect("a selected path");
    assert!(selected.is_relay(), "the only path is the relay's");
    connection.close(0u32.into(), b"done");
}

#[tokio::test]
#[ignore = "needs a BisBig API: see the file's header"]
async fn a_subscribed_account_signs_in_registers_gets_a_pass_and_removes_the_device() {
    let Some((base, keeper)) = subscribed().await else {
        return;
    };

    let status = keeper.status().await.expect("status");
    let sub = status
        .subscription
        .expect("the test account has a subscription");
    assert_eq!(sub.state, "active");
    // The package's own limit, whatever it is (none: no limit).
    assert!(status.device_limit.is_none_or(|limit| limit >= 1));
    assert!(
        !status.new_device_limit_reached,
        "under 30 new devices today"
    );
    assert!(!status.blocked);

    let api = new_sign_in(&base, &keeper).await;
    let device = register(&api, "Kriyon test").await;
    // Registering again is safe.
    let again = api
        .register(&device.key, "Kriyon test", "macos")
        .await
        .expect("register again");
    assert_eq!(again.device_id, device.id);

    let pass = api.pass(&device.key).await.expect("pass");
    assert!(pass.pass.starts_with("kp1."), "a kp1 pass");
    assert!(pass.pass.len() <= 512, "within the relay's size limit");
    assert!(pass.relay_url.starts_with("https://"));
    assert!(pass.renew_after < pass.expires_at);
    // A pass lasts three days at most (a minute's slack for the clocks).
    let expires = parse_utc(&pass.expires_at).expect("the API's time format");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock")
        .as_secs();
    assert!(expires > now, "not yet expired");
    assert!(expires <= now + 3 * 86_400 + 60, "three days at most");

    let listed = api.status().await.expect("status");
    assert!(listed.devices.iter().any(|d| d.device_key == device.key));

    remove(&keeper, &[&device]).await;
    assert!(removed_or_signed_out(api.pass(&device.key).await));
}

#[tokio::test]
#[ignore = "needs a BisBig API: see the file's header"]
async fn the_contract_refusals_reach_the_app_as_named() {
    let Some((base, api)) = subscribed().await else {
        return;
    };

    // No token, or a bad one: sign in again.
    let bad = RelayApi::new(&base, DESKTOP_CLIENT_ID)
        .expect("client")
        .signed_in("not-a-token");
    assert_eq!(refused(bad.status().await), ApiRefusal::SignedOut);

    // A key never registered.
    let never = hex(&public_id(&generate_secret_key()));
    assert_eq!(refused(api.pass(&never).await), ApiRefusal::DeviceUnknown);

    // An account without a subscription.
    if let Some(free_api) = free_account(&base).await {
        // Never subscribed, or a first payment still pending: no pass either way.
        let status = free_api.status().await.expect("status");
        assert!(status
            .subscription
            .as_ref()
            .is_none_or(|sub| sub.state != "active"));
        let device = register(&free_api, "Kriyon test").await;
        assert_eq!(
            refused(free_api.pass(&device.key).await),
            ApiRefusal::NoSubscription
        );
        remove(&free_api, &[&device]).await;
    }
}

#[tokio::test]
#[ignore = "needs a BisBig API: see the file's header"]
async fn the_device_limit_is_refused_as_named() {
    let Some((base, keeper)) = subscribed().await else {
        return;
    };
    let status = keeper.status().await.expect("status");
    let Some(limit) = status.device_limit else {
        eprintln!("skipped: the test account's package has no device limit");
        return;
    };
    // Each run adds up to `limit` new devices, and one person may add 30 a
    // day: a few runs in a day end in `RateLimited` instead.
    let room = (limit as usize).saturating_sub(status.devices.len());
    let api = new_sign_in(&base, &keeper).await;
    let mut added = Vec::new();
    for _ in 0..room {
        added.push(register(&api, "Kriyon limit test").await);
    }
    let over = hex(&public_id(&generate_secret_key()));
    let result = api.register(&over, "Kriyon limit test", "macos").await;
    remove(&keeper, &added.iter().collect::<Vec<_>>()).await;
    // Refused as named, in the API's own words with the package's number.
    match result {
        Err(ApiError::Refused(ApiRefusal::DeviceLimit, Some(words))) => {
            assert!(words.contains(&limit.to_string()), "{words}");
        }
        other => panic!("expected the device limit in the API's words, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs a BisBig API and its relay: see the file's header"]
async fn two_devices_reach_each_other_through_the_relay_alone() {
    let Some((base, keeper)) = subscribed().await else {
        return;
    };
    let api = new_sign_in(&base, &keeper).await;
    let host = register(&api, "Kriyon test host").await;
    let phone = register(&api, "Kriyon test phone").await;
    let host_pass = api.pass(&host.key).await.expect("host pass");
    let phone_pass = api.pass(&phone.key).await.expect("phone pass");
    let url = relay_url(&host_pass);

    // The host as the app binds it; the phone with no UDP or LAN at all, so
    // the only way between them is the relay.
    let host_end = app_endpoint(&host, &host_pass).await;
    assert_eq!(relay_word(&host_end, Duration::from_secs(20)).await, Ok(()));
    let phone_end = relay_only(phone.secret, &url, Some(&phone_pass.pass)).await;
    assert_eq!(
        relay_word(&phone_end, Duration::from_secs(20)).await,
        Ok(())
    );

    let answered = echo(&host_end);
    ping_through(&phone_end, public_id(&host.secret), &url).await;
    answered.await.expect("the host answered");

    // Renewal: a new pass, and a rebuilt endpoint with it, reaches the host
    // again (iroh reads the token only when the endpoint starts).
    phone_end.close().await;
    let renewed = api.pass(&phone.key).await.expect("a new pass");
    let phone_end = relay_only(phone.secret, &url, Some(&renewed.pass)).await;
    assert_eq!(
        relay_word(&phone_end, Duration::from_secs(20)).await,
        Ok(())
    );
    let answered = echo(&host_end);
    ping_through(&phone_end, public_id(&host.secret), &url).await;
    answered.await.expect("the host answered again");

    phone_end.close().await;
    host_end.close().await;
    remove(&keeper, &[&host, &phone]).await;
}

#[tokio::test]
#[ignore = "needs a BisBig API and its relay: see the file's header"]
async fn the_relay_refuses_as_the_contract_says() {
    let Some((base, keeper)) = subscribed().await else {
        return;
    };
    let api = new_sign_in(&base, &keeper).await;
    let one = register(&api, "Kriyon test one").await;
    let other = register(&api, "Kriyon test other").await;
    let pass = api.pass(&one.key).await.expect("pass");
    let url = relay_url(&pass);

    // Another device's pass: refused with pass-wrong-device, which calls for
    // fetching this device's own.
    let wrong = relay_only(other.secret, &url, Some(&pass.pass)).await;
    assert_eq!(
        relay_refusal(&wrong, Duration::from_secs(20)).await,
        RelayAction::Renew
    );
    wrong.close().await;

    // No pass at all: HTTP 401 before the handshake, which is reported.
    let none = relay_only(other.secret, &url, None).await;
    assert_eq!(
        relay_refusal(&none, Duration::from_secs(20)).await,
        RelayAction::Report
    );
    none.close().await;

    // A device removed while connected: the relay drops it within about a
    // minute, and then refuses it as removed; a new connection is refused too.
    let connected = relay_only(one.secret, &url, Some(&pass.pass)).await;
    assert_eq!(
        relay_word(&connected, Duration::from_secs(20)).await,
        Ok(())
    );
    remove(&keeper, &[&one, &other]).await;
    assert!(removed_or_signed_out(api.pass(&one.key).await));
    tokio::time::sleep(Duration::from_secs(75)).await;
    let fresh = relay_only(one.secret, &url, Some(&pass.pass)).await;
    let fresh_word = relay_word(&fresh, Duration::from_secs(20)).await;
    fresh.close().await;
    assert_eq!(fresh_word, Err(RelayAction::Removed), "a new connection");
    let dropped = relay_refusal(&connected, Duration::from_secs(60)).await;
    connected.close().await;
    assert_eq!(dropped, RelayAction::Removed, "the live connection");
}

#[tokio::test]
#[ignore = "needs a BisBig API: see the file's header"]
async fn a_computer_signs_a_phone_in_with_its_own_account() {
    use kriyon_relay_client::api::MOBILE_CLIENT_ID;
    let Some((base, computer)) = subscribed().await else {
        return;
    };
    let code = approved_code(&base, &computer, MOBILE_CLIENT_ID).await;
    // Approved once: a second approval is refused, even before the phone has
    // its token.
    match refused(computer.approve(&code.user_code).await) {
        ApiRefusal::RateLimited => {
            eprintln!("skipped the second approval: too many look-ups for now");
        }
        why => assert_eq!(why, ApiRefusal::Unavailable, "the OAuth refusal"),
    }
    let phone = redeem(&base, MOBILE_CLIENT_ID, &code).await;
    let status = phone.status().await.expect("the phone reads the account");
    assert_eq!(
        status.subscription.map(|sub| sub.state).as_deref(),
        Some("active"),
        "the same, subscribed account"
    );
}

#[tokio::test]
#[ignore = "needs a BisBig API, its relay and an operator to ban: see the file's header"]
async fn a_banned_account_is_dropped_and_refused() {
    let Some(base) = env("KRIYON_RELAY_LIVE_API") else {
        return;
    };
    let Some(token) = env("KRIYON_RELAY_LIVE_BLOCKED_TOKEN") else {
        eprintln!("skipped: KRIYON_RELAY_LIVE_BLOCKED_TOKEN not set");
        return;
    };
    let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
        .expect("client")
        .signed_in(&token);
    let device = register(&api, "Kriyon test banned").await;
    let pass = api.pass(&device.key).await.expect("pass");
    let url = relay_url(&pass);
    let connected = relay_only(device.secret, &url, Some(&pass.pass)).await;
    assert_eq!(
        relay_word(&connected, Duration::from_secs(20)).await,
        Ok(())
    );
    eprintln!("connected: ban the account now");
    // The relay reads the block list every minute; the ban may take a while
    // to be made.
    let dropped = relay_refusal(&connected, Duration::from_secs(300)).await;
    connected.close().await;
    assert_eq!(dropped, RelayAction::CheckStatus, "the live connection");
    let fresh = relay_only(device.secret, &url, Some(&pass.pass)).await;
    let fresh_word = relay_word(&fresh, Duration::from_secs(20)).await;
    fresh.close().await;
    assert_eq!(
        fresh_word,
        Err(RelayAction::CheckStatus),
        "a new connection"
    );
    assert_eq!(
        refused(api.pass(&device.key).await),
        ApiRefusal::AccountBlocked
    );
    // A banned account can still remove its devices.
    remove(&api, &[&device]).await;
}
