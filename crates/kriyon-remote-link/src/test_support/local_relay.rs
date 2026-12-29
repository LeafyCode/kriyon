//! A local iroh relay, and endpoints on it, for tests of what goes through a
//! relay (the `test-relay` feature). Nothing of the real relay's is used.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::presets;
use iroh::{Endpoint, RelayConfig, RelayMode, RelayUrl, SecretKey};
pub use iroh_relay::server::{Access, AccessControl, ClientRequest, Server};
use iroh_relay::server::{CertConfig, RelayConfig as RelayServerConfig, ServerConfig, TlsConfig};

/// A relay on loopback with `check`, serving https on `https` (port 0: any).
///
/// # Panics
/// When it can't be started.
pub async fn relay(
    check: Arc<impl AccessControl + 'static>,
    https: SocketAddr,
) -> (Server, RelayUrl) {
    let mut tries = 0;
    loop {
        let (_certs, server_config) =
            iroh_relay::server::testing::self_signed_tls_certs_and_config();
        let mut config = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 0));
        config.tls = Some(TlsConfig::new(https, CertConfig::Manual { server_config }));
        config.key_cache_capacity = Some(1024);
        config.access = Arc::clone(&check) as _;
        let mut server = ServerConfig::default();
        server.relay = Some(config);
        // A fixed port may still be held for a moment by the relay before.
        match Server::spawn(server).await {
            Ok(server) => {
                let url = format!("https://{}", server.https_addr().expect("https"))
                    .parse()
                    .expect("a url");
                return (server, url);
            }
            Err(why) => {
                tries += 1;
                assert!(tries < 40, "relay: {why:?}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

/// An endpoint that reaches others only through the relay at `url`, with
/// `pass`: no IP transport at all, so no direct path either.
///
/// # Panics
/// When it can't bind.
pub async fn relay_only(
    key: [u8; 32],
    url: &RelayUrl,
    pass: &str,
    alpns: Vec<Vec<u8>>,
) -> Endpoint {
    on_relay(key, url, pass, alpns, false).await
}

/// An endpoint on the relay at `url`, with `pass`; with `direct`, on
/// loopback too, as two devices on one network are.
///
/// # Panics
/// When it can't bind.
pub async fn on_relay(
    key: [u8; 32],
    url: &RelayUrl,
    pass: &str,
    alpns: Vec<Vec<u8>>,
    direct: bool,
) -> Endpoint {
    let builder = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&key))
        .alpns(alpns)
        .relay_mode(RelayMode::Custom(
            RelayConfig::from(url.clone())
                .with_auth_token(pass.to_string())
                .into(),
        ))
        // The local relay's certificate is self-signed.
        .ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify())
        // The app's own QUIC settings, so the relay tests time what it sends.
        .transport_config(crate::endpoint::transport_config())
        .clear_ip_transports();
    let builder = if direct {
        builder
            .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .expect("a loopback address")
    } else {
        builder
    };
    builder.bind().await.expect("binds")
}
