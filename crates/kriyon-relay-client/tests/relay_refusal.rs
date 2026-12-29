//! What the person is told while the relay keeps a device out, end to end on
//! loopback: a local iroh relay that refuses with the contract's
//! `account-blocked`, a fake API for the account's status, and the keeper
//! watching a real endpoint. Nothing of the real relay's is used.

use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::presets;
use iroh::{Endpoint, RelayConfig, RelayMode, RelayUrl, SecretKey};
use iroh_relay::server::{
    Access, AccessControl, CertConfig, ClientRequest, RelayConfig as RelayServerConfig, Server,
    ServerConfig, TlsConfig,
};
use kriyon_relay_client::api::test_api::{fake_api, run, Seen};
use kriyon_relay_client::api::DESKTOP_CLIENT_ID;
use kriyon_relay_client::keeper::{InUse, PassKeeper, Rebind};
use kriyon_relay_client::runtime::{RelayRuntime, RelaySetup, ThisDevice};
use kriyon_remote_link::keys::SecretVault;
use kriyon_remote_link::RelayAccess;

/// The relay's block list, with the one account on it or not.
#[derive(Debug)]
struct BlockList(AtomicBool);

impl AccessControl for BlockList {
    fn on_connect(&self, _: &ClientRequest) -> impl Future<Output = Access> + Send {
        std::future::ready(if self.0.load(Ordering::Relaxed) {
            Access::Deny {
                reason: Some("account-blocked".into()),
            }
        } else {
            Access::Allow
        })
    }
}

async fn local_relay(list: &Arc<BlockList>) -> (Server, RelayUrl) {
    let (_certs, server_config) = iroh_relay::server::testing::self_signed_tls_certs_and_config();
    let mut config = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 0));
    config.tls = Some(TlsConfig::new(
        (Ipv4Addr::LOCALHOST, 0),
        CertConfig::Manual { server_config },
    ));
    config.key_cache_capacity = Some(1024);
    config.access = Arc::clone(list) as _;
    let mut server = ServerConfig::default();
    server.relay = Some(config);
    let server = Server::spawn(server).await.expect("relay");
    let url = format!("https://{}", server.https_addr().expect("https"))
        .parse()
        .expect("a url");
    (server, url)
}

async fn endpoint_on(url: &RelayUrl) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&[3; 32]))
        .relay_mode(RelayMode::Custom(
            RelayConfig::from(url.clone())
                .with_auth_token("kp1.test".to_string())
                .into(),
        ))
        // The local relay's certificate is self-signed.
        .ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify())
        .clear_ip_transports()
        .bind()
        .await
        .expect("binds")
}

/// A keychain item that is always readable: signed in, the relay on.
struct SignedIn;

impl SecretVault for SignedIn {
    fn read(&self) -> Result<Option<Vec<u8>>, String> {
        Ok(Some(br#"{"token":"tok","on":true,"pass":null}"#.to_vec()))
    }
    fn write(&self, _: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn remove(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The app: its relay, and how often it told the settings to read again.
struct App {
    relay: RelayRuntime,
    changes: AtomicUsize,
}

// Nothing here is bound again: only what the relay says is watched.
#[allow(clippy::unused_async_trait_impl)]
impl Rebind for App {
    fn relay(&self) -> &RelayRuntime {
        &self.relay
    }
    fn this_device(&self) -> Option<ThisDevice> {
        None
    }
    async fn want(&self, _: Option<(RelayAccess, u64)>) -> InUse {
        InUse {
            stale: false,
            expires_s: None,
        }
    }
    async fn quiet(&self) -> bool {
        true
    }
    async fn rebind(&self, _: Option<(RelayAccess, u64)>) -> Result<(), String> {
        Ok(())
    }
    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }
}

/// The app with an account whose status is `subscription` and `blocked`.
fn app(subscription: &str, blocked: bool) -> (App, Arc<Mutex<Vec<Seen>>>) {
    let status = format!(
        r#"{{"data":{{"subscription":{subscription},"devices":[],"deviceLimit":10,"blocked":{blocked}}},"meta":{{}}}}"#
    );
    let (base, seen) = fake_api(move |line, _| match line {
        "GET /api/v1/kriyon-relay/status" => (200, status.clone()),
        _ => (404, "{}".into()),
    });
    let setup = RelaySetup {
        api: base,
        web: None,
        client_id: DESKTOP_CLIENT_ID,
    };
    let app = App {
        relay: RelayRuntime::new(Some(setup), Box::new(SignedIn)),
        changes: AtomicUsize::new(0),
    };
    (app, seen)
}

/// Wait until what the person is told is `words`; panics with what they were
/// told instead.
async fn told(app: &App, words: Option<&str>) {
    let mut last = None;
    for _ in 0..400 {
        last = app.relay.view().await.problem;
        if last.as_deref() == words {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("told {last:?}, not {words:?}");
}

const ACTIVE: &str =
    r#"{"state":"active","plan":"monthly","paidUntil":"2027-01-28T00:00:00.000Z"}"#;

/// Someone who subscribed again: the API gives passes at once, and the
/// relay's block list still has the account until it is next read.
#[test]
fn a_paid_account_the_relay_has_not_caught_up_with_is_never_called_suspended() {
    run(async {
        let list = Arc::new(BlockList(AtomicBool::new(true)));
        let (_relay, url) = local_relay(&list).await;
        let endpoint = endpoint_on(&url).await;
        let (app, seen) = app(ACTIVE, false);
        let keeper = PassKeeper::default();
        let person = async {
            told(
                &app,
                Some("Our relay hasn't let this device in yet. Kriyon keeps trying"),
            )
            .await;
            // Refused again and again meanwhile.
            tokio::time::sleep(Duration::from_secs(1)).await;
            list.0.store(false, Ordering::Relaxed);
            told(&app, None).await;
        };
        tokio::select! {
            () = keeper.watch(&endpoint, &app) => panic!("the endpoint closed"),
            () = person => {}
        }
        assert_eq!(
            seen.lock().expect("seen").len(),
            1,
            "the status, asked once"
        );
        assert_eq!(app.changes.load(Ordering::Relaxed), 2, "said, then over");
        endpoint.close().await;
    });
}

#[test]
fn an_account_that_may_not_use_the_relay_is_told_why() {
    run(async {
        let list = Arc::new(BlockList(AtomicBool::new(true)));
        let (_relay, url) = local_relay(&list).await;
        for (subscription, blocked, words) in [
            (ACTIVE, true, "Relay access is suspended for this account"),
            ("null", false, "Our relay needs a subscription"),
        ] {
            let endpoint = endpoint_on(&url).await;
            let (app, _seen) = app(subscription, blocked);
            let keeper = PassKeeper::default();
            tokio::select! {
                () = keeper.watch(&endpoint, &app) => panic!("the endpoint closed"),
                () = told(&app, Some(words)) => {}
            }
            endpoint.close().await;
        }
    });
}
