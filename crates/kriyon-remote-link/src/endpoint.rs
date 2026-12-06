//! Building an iroh endpoint the way the spec asks (§2).

use std::net::SocketAddr;

use iroh::endpoint::{presets, BindOpts, QuicTransportConfig, VarInt};
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, RelayConfig, RelayMode, RelayUrl, SecretKey};
use kriyon_remote::codec::CodecError;
use kriyon_remote::device_view::refusal_words;
use kriyon_remote::link_policy::{close_words, CloseCode};
use kriyon_remote::message::{EndpointId, RefuseReason};
use rustls_pki_types::pem::PemObject as _;
use rustls_pki_types::CertificateDer;

/// The remote protocol, major version 1.
pub const ALPN_REMOTE: &[u8] = b"kriyon/remote/1";

/// Pairing, major version 1.
pub const ALPN_PAIR: &[u8] = b"kriyon/pair/1";

/// The most bidirectional streams on one connection: the control stream and
/// up to 15 session streams.
pub const MAX_STREAMS: u32 = 16;

/// How much a new connection may send before its first acknowledgement:
/// two full `Entries` messages ([`kriyon_remote::entries::ENTRIES_MESSAGE_MAX`]).
/// QUIC's usual start (about 14 KB, doubling each round trip) took three
/// round trips to bring a session's first readable page on a new link; with
/// this it comes in one, as an older page does (spec §12). Sends are paced
/// over the round trip, so the start is no burst.
pub const INITIAL_WINDOW: u64 = 2 * kriyon_remote::entries::ENTRIES_MESSAGE_MAX as u64;

/// How an endpoint is set up.
#[derive(Clone, Debug)]
pub struct LinkConfig {
    /// The [Device key]'s secret half. Kept by the caller (the OS keychain).
    pub secret_key: [u8; 32],
    /// Where to listen: `0.0.0.0:0` by default, a fixed port for Tailscale,
    /// `127.0.0.1:0` in tests.
    pub bind: SocketAddr,
    /// Our relay and this device's [Relay pass], when the person subscribes;
    /// none otherwise.
    pub relay: Option<RelayAccess>,
}

/// A relay and the pass that lets this device use it.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayAccess {
    pub url: RelayUrl,
    /// Opaque: sent to the relay as it is, never read.
    pub pass: String,
}

/// The pass is a credential: a debug print shows the relay, never the pass.
impl std::fmt::Debug for RelayAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayAccess")
            .field("url", &self.url)
            .field("pass", &"<redacted>")
            .finish()
    }
}

/// The relay setup for `config`: none, or our relay with the pass as its
/// auth token.
#[must_use]
pub fn relay_mode(config: &LinkConfig) -> RelayMode {
    config.relay.as_ref().map_or(RelayMode::Disabled, |relay| {
        // iroh sends the token as `Authorization: Bearer <pass>`, and reads
        // it once, when the endpoint starts: a new pass needs a new endpoint.
        RelayMode::Custom(
            RelayConfig::from(relay.url.clone())
                .with_auth_token(relay.pass.clone())
                .into(),
        )
    })
}

/// The extra certificates `pem` names, for a local test relay with its own
/// certificate authority: read only when `debug` (a dev or smoke build), so a
/// release build trusts nothing but the built-in roots. Unreadable text adds
/// nothing.
#[must_use]
pub fn relay_roots(pem: Option<&str>, debug: bool) -> Vec<CertificateDer<'static>> {
    let Some(pem) = pem.filter(|pem| debug && !pem.trim().is_empty()) else {
        return Vec::new();
    };
    let roots: Vec<_> = CertificateDer::pem_slice_iter(pem.as_bytes())
        .filter_map(Result::ok)
        .collect();
    if roots.is_empty() {
        eprintln!("kriyon: KRIYON_RELAY_CA holds no certificate: ignored");
    }
    roots
}

/// How a relay's certificate is checked: against the built-in web roots,
/// plus `extra`. Checks stay on either way.
#[must_use]
pub fn relay_trust(extra: Vec<CertificateDer<'static>>) -> CaTlsConfig {
    CaTlsConfig::embedded().with_extra_roots(extra)
}

/// This build's relay trust: [`relay_trust`] with the certificate
/// `KRIYON_RELAY_CA` held at build time, in a debug build only.
fn build_relay_trust() -> CaTlsConfig {
    relay_trust(relay_roots(
        option_env!("KRIYON_RELAY_CA"),
        cfg!(debug_assertions),
    ))
}

impl LinkConfig {
    /// Any port on every interface, no relay.
    #[must_use]
    pub fn new(secret_key: [u8; 32]) -> Self {
        Self {
            secret_key,
            bind: SocketAddr::from(([0, 0, 0, 0], 0)),
            relay: None,
        }
    }
}

/// Why a link operation failed.
#[derive(Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The endpoint couldn't be set up.
    Bind(String),
    /// The peer couldn't be reached, or the connection broke.
    Connect(String),
    /// The other side closed the connection, with our code if it sent one.
    Closed(Option<CloseCode>),
    /// The peer sent something the codec refused.
    Protocol(CodecError),
    /// The host refused the request.
    Refused(RefuseReason),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Words a person reads, on the desktop and the phone alike; the
            // inner reasons are for logs, through Debug.
            Self::Bind(_) => f.write_str(
                "Kriyon couldn't start its network link on this device. Restart Kriyon and try again.",
            ),
            Self::Connect(_) => f.write_str(
                "Can't reach that computer. It may be asleep or offline; check it's on, then try again.",
            ),
            Self::Closed(code) => f.write_str(close_words(*code)),
            Self::Protocol(_) => f.write_str(close_words(Some(CloseCode::ProtocolError))),
            Self::Refused(reason) => f.write_str(refusal_words(*reason)),
        }
    }
}

impl std::error::Error for LinkError {}

/// Bind an endpoint for `alpns` (none for a device, which only dials out).
///
/// # Errors
/// [`LinkError::Bind`].
pub async fn bind(config: &LinkConfig, alpns: Vec<Vec<u8>>) -> Result<Endpoint, LinkError> {
    let bind_err = |e: &dyn std::fmt::Display| LinkError::Bind(e.to_string());
    let transport = transport_config();
    let relay = relay_mode(config);
    // On every IPv4 interface, IPv6 too on the same port where it can be
    // had (Tailscale's IPv6 addresses, say); a missing IPv6 is no error.
    let also_v6 = (config.bind.ip() == std::net::Ipv4Addr::UNSPECIFIED)
        .then(|| SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, config.bind.port())));
    // The minimal preset: no address lookup of any kind. Devices learn the
    // host's addresses at pairing.
    let builder = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&config.secret_key))
        .alpns(alpns)
        .relay_mode(relay)
        .ca_tls_config(build_relay_trust())
        // No session tickets, so this endpoint never sends 0-RTT data, which
        // could be replayed. A host never reads a stream before the handshake
        // completes either, so replayed early data from elsewhere is never
        // acted on.
        .max_tls_tickets(0)
        .transport_config(transport)
        .clear_ip_transports()
        .bind_addr(config.bind)
        .map_err(|e| bind_err(&e))?;
    let builder = match also_v6 {
        Some(v6) => builder
            .bind_addr_with_opts(v6, BindOpts::default().set_is_required(false))
            .map_err(|e| bind_err(&e))?,
        None => builder,
    };
    let endpoint = builder.bind().await.map_err(|e| bind_err(&e))?;
    Ok(endpoint)
}

/// The QUIC settings every endpoint uses: its streams, and how fast a new
/// connection starts sending ([`INITIAL_WINDOW`]).
#[must_use]
pub fn transport_config() -> QuicTransportConfig {
    let cubic = noq_proto::congestion::CubicConfig::default()
        .initial_window(INITIAL_WINDOW)
        .clone();
    QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(VarInt::from_u32(MAX_STREAMS))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .congestion_controller_factory(std::sync::Arc::new(cubic))
        .build()
}

/// A new [Device key] secret, from the OS's random source.
#[must_use]
pub fn generate_secret_key() -> [u8; 32] {
    SecretKey::generate().to_bytes()
}

/// The endpoint id (public half) of the [Device key] secret `secret_key`.
#[must_use]
pub fn public_id(secret_key: &[u8; 32]) -> EndpointId {
    *SecretKey::from_bytes(secret_key).public().as_bytes()
}

/// The 32 bytes of an endpoint's id.
#[must_use]
pub fn id_bytes(endpoint: &Endpoint) -> EndpointId {
    *endpoint.id().as_bytes()
}

/// The close code a closed connection carries, if it is one of ours.
#[must_use]
pub fn close_code(error: &iroh::endpoint::ConnectionError) -> Option<CloseCode> {
    match error {
        iroh::endpoint::ConnectionError::ApplicationClosed(close) => {
            CloseCode::from_code(close.error_code.into_inner())
        }
        _ => None,
    }
}

/// Close `connection` with `code`.
pub fn close(connection: &iroh::endpoint::Connection, code: CloseCode) {
    connection.close(VarInt::from_u32(code as u32), b"");
}

/// The [`LinkError`] for a connection that went away.
pub(crate) fn gone(error: &iroh::endpoint::ConnectionError) -> LinkError {
    match close_code(error) {
        Some(code) => LinkError::Closed(Some(code)),
        None => LinkError::Connect(error.to_string()),
    }
}

#[cfg(test)]
mod relay_trust_tests {
    use super::*;
    use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

    /// A test-only certificate for `localhost` (its key was thrown away).
    const TEST_PEM: &str = include_str!("../tests/fixtures/test-relay-ca.pem");

    /// Whether `trust` accepts `cert` for `localhost`, checking it in full.
    fn accepts(trust: &iroh::tls::CaTlsConfig, cert: &CertificateDer<'static>) -> bool {
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let verifier = trust.server_cert_verifier(provider).expect("a verifier");
        verifier
            .verify_server_cert(
                cert,
                &[],
                &ServerName::try_from("localhost").expect("a name"),
                &[],
                UnixTime::now(),
            )
            .is_ok()
    }

    #[test]
    fn a_release_build_ignores_the_extra_relay_certificate() {
        assert_eq!(
            relay_roots(Some(TEST_PEM), false),
            Vec::<CertificateDer<'static>>::new()
        );
    }

    #[test]
    fn a_dev_build_reads_the_extra_relay_certificate() {
        assert_eq!(relay_roots(Some(TEST_PEM), true).len(), 1);
    }

    #[test]
    fn no_or_unreadable_certificate_adds_nothing() {
        assert_eq!(
            relay_roots(None, true),
            Vec::<CertificateDer<'static>>::new()
        );
        assert_eq!(
            relay_roots(Some("  "), true),
            Vec::<CertificateDer<'static>>::new()
        );
        assert_eq!(
            relay_roots(Some("not a certificate"), true),
            Vec::<CertificateDer<'static>>::new()
        );
    }

    #[test]
    fn the_extra_certificate_is_trusted_with_checks_still_on() {
        let (certs, _) = iroh_relay::server::testing::self_signed_tls_certs_and_config();
        let cert = certs[0].clone();
        // The built-in roots alone don't know a local relay's own certificate.
        assert!(!accepts(&relay_trust(Vec::new()), &cert));
        // Added, it is trusted; another unknown one still isn't.
        assert!(accepts(&relay_trust(vec![cert.clone()]), &cert));
        let (other, _) = iroh_relay::server::testing::self_signed_tls_certs_and_config();
        assert!(!accepts(&relay_trust(vec![cert]), &other[0]));
    }
}

#[cfg(test)]
mod relay_tests {
    use super::*;

    #[test]
    fn a_relay_access_never_prints_its_pass() {
        let access = RelayAccess {
            url: "https://relay.example.test/".parse().expect("url"),
            pass: "secret-pass".into(),
        };
        let printed = format!("{access:?}");
        assert!(!printed.contains("secret-pass"), "{printed}");
        assert!(printed.contains("relay.example.test"), "{printed}");
    }

    #[test]
    fn link_errors_read_as_plain_words_with_no_inner_names() {
        let errors = [
            LinkError::Bind("address in use".into()),
            LinkError::Connect("ConnectionError(TransportError(crypto error 42))".into()),
            LinkError::Closed(Some(CloseCode::NoPairing)),
            LinkError::Closed(None),
            LinkError::Protocol(CodecError::Malformed),
            LinkError::Refused(RefuseReason::NotPaired),
        ];
        for error in errors {
            let words = error.to_string();
            for raw in [
                "Some(",
                "crypto",
                "Error",
                "Malformed",
                "NotPaired",
                "in use",
            ] {
                assert!(!words.contains(raw), "{words}");
            }
        }
        assert_eq!(
            LinkError::Closed(Some(CloseCode::NoPairing)).to_string(),
            "This pairing code has expired or was already used. Make a new one on the computer."
        );
        assert_eq!(
            LinkError::Refused(RefuseReason::NotPaired).to_string(),
            "This device isn't paired with that computer any more."
        );
    }

    #[test]
    fn no_relay_unless_one_is_set() {
        assert_eq!(relay_mode(&LinkConfig::new([1; 32])), RelayMode::Disabled);
    }

    #[test]
    fn our_relay_carries_the_pass_untouched_as_its_auth_token() {
        let url: RelayUrl = "https://relay.example.test/".parse().expect("url");
        let pass = "kp1.AQ8eLTxLWml4h5altMPS4fCgmqX0emdZgC_5VfjcLSoUpcmdI76X-GQSf_k4NFWk8AAAAABq96SAAAAAAGsfMYA.vg7dZ8vaIGxbWpMVoOvTHz28Lbk9B9LnD9v15n4spiy5_rxih0c_gDHWoz9M5OnDnn3vuuPcF_qIBrPzSEvMDA";
        let config = LinkConfig {
            relay: Some(RelayAccess {
                url: url.clone(),
                pass: pass.into(),
            }),
            ..LinkConfig::new([1; 32])
        };
        let RelayMode::Custom(map) = relay_mode(&config) else {
            panic!("a custom relay");
        };
        assert_eq!(map.len(), 1);
        let relay = map.get(&url).expect("our relay");
        assert_eq!(relay.auth_token.as_deref(), Some(pass));
    }

    #[test]
    fn a_secret_keys_endpoint_id_is_its_ed25519_public_key() {
        // The device key of the relay contract's test vector.
        let id = public_id(&[0x22; 32]);
        assert_eq!(
            id,
            [
                0xa0, 0x9a, 0xa5, 0xf4, 0x7a, 0x67, 0x59, 0x80, 0x2f, 0xf9, 0x55, 0xf8, 0xdc, 0x2d,
                0x2a, 0x14, 0xa5, 0xc9, 0x9d, 0x23, 0xbe, 0x97, 0xf8, 0x64, 0x12, 0x7f, 0xf9, 0x38,
                0x34, 0x55, 0xa4, 0xf0
            ]
        );
    }
}
