//! The `BisBig` API calls our relay needs (the [Relay pass] contract,
//! `docs/superpowers/specs/2026-11-13-relay-pass-contract.md`): [Device
//! sign-in], registering this device, fetching its pass, the account's
//! status, removing a device. The API's address comes from build-time
//! configuration, never the source. The pass is opaque: carried, never read.

use kriyon_remote::relay::{gives_access, ApiRefusal, SignInPoll};
use serde::{Deserialize, Serialize};

/// The desktop app's client id for device sign-in.
pub const DESKTOP_CLIENT_ID: &str = "kriyon-desktop";
/// The phone app's client id for device sign-in.
pub const MOBILE_CLIENT_ID: &str = "kriyon-mobile";
/// Where the device-code sign-in lives, under the API base.
const AUTH: &str = "/api/v1/admin/auth";
/// Where the relay's calls live, under the API base.
const RELAY: &str = "/api/v1/kriyon-relay";

/// Why a call didn't give its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiError {
    /// The API answered with a refusal the contract names; with it, the
    /// API's own words where the contract has the app show them as they are
    /// (`ApiRefusal::api_words`: the device limit and the rate limit).
    Refused(ApiRefusal, Option<String>),
    /// The API couldn't be reached, or answered something unreadable: keep
    /// the pass in hand.
    Unreachable(String),
}

/// The start of a [Device sign-in].
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// A pass and when to use and renew it.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PassReply {
    /// Opaque: stored and sent as it is.
    pub pass: String,
    pub expires_at: String,
    pub renew_after: String,
    pub relay_url: String,
}

/// The pass is a credential: a debug print shows the rest, never the pass.
impl std::fmt::Debug for PassReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PassReply")
            .field("pass", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("renew_after", &self.renew_after)
            .field("relay_url", &self.relay_url)
            .finish()
    }
}

/// A device registered on the relay account.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RelayDevice {
    pub device_id: String,
    pub device_key: String,
    pub name: String,
    pub platform: String,
    #[serde(default)]
    pub last_pass_at: Option<String>,
}

/// The subscription behind the person's relay seat: their own, or a team's
/// that gave them a seat.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    /// `pending | active | past_due | canceled | expired`.
    pub state: String,
    pub plan: String,
    /// None while a subscription is pending (not paid yet). On a free trial,
    /// when the trial ends.
    #[serde(default)]
    pub paid_until: Option<String>,
    /// A free trial, cancelled or not: nothing has been paid yet. An API from
    /// before this says nothing.
    #[serde(default)]
    pub on_trial: bool,
}

/// `GET /status`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RelayStatus {
    /// None when the person holds no seat: never subscribed, or a team took
    /// the seat back.
    pub subscription: Option<Subscription>,
    pub devices: Vec<RelayDevice>,
    /// How many devices the person's package lets them register; `None`: no
    /// limit. Never assumed: packages differ.
    pub device_limit: Option<u32>,
    /// The person added 30 new devices in the last day: a new one is refused
    /// until the day has moved on. An API from before this says nothing.
    #[serde(default)]
    pub new_device_limit_reached: bool,
    pub blocked: bool,
}

impl RelayStatus {
    /// Why the account may not use the relay now, as a pass would be refused;
    /// `None` when it may.
    #[must_use]
    pub fn refusal(&self) -> Option<ApiRefusal> {
        let state = self.subscription.as_ref().map(|one| one.state.as_str());
        if self.blocked {
            Some(ApiRefusal::AccountBlocked)
        } else if gives_access(state) {
            None
        } else {
            Some(ApiRefusal::NoSubscription)
        }
    }
}

/// The `BisBig` API, signed in or not.
pub struct RelayApi {
    base: String,
    client_id: &'static str,
    token: Option<String>,
    http: reqwest::Client,
}

/// A success in the API's envelope.
#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

/// An error in the API's envelope.
#[derive(Deserialize)]
struct ErrorBody {
    error: ErrorCode,
}

#[derive(Deserialize)]
struct ErrorCode {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// The refusal an HTTP `status` with this error `body` means, with the API's
/// own words where the contract has them shown.
fn refused(status: reqwest::StatusCode, body: &[u8]) -> ApiError {
    let error = serde_json::from_slice::<ErrorBody>(body)
        .ok()
        .map(|body| body.error);
    let (code, message) = error.map_or((None, None), |error| (error.code, error.message));
    let refusal = ApiRefusal::from_reply(status.as_u16(), code.as_deref());
    ApiError::Refused(refusal, refusal.api_words(message.as_deref()))
}

/// A device-code token reply: the token, or an OAuth error.
#[derive(Deserialize)]
struct TokenReply {
    access_token: Option<String>,
    error: Option<String>,
}

/// The HTTP client every call out of the app is made with (the relay API,
/// the push sender): 20 seconds a call, checked against the system's roots.
/// On Android the platform verifier fails without a JNI handle ("Expect
/// rustls-platform-verifier to be initialized"), so the Mozilla roots iroh
/// also trusts for the relay are used there.
///
/// # Errors
/// When the client can't be made.
pub fn http_client() -> Result<reqwest::Client, String> {
    client_with_roots(cfg!(target_os = "android"))
}

/// [`http_client`], with the built-in roots alone when `embedded`.
fn client_with_roots(embedded: bool) -> Result<reqwest::Client, String> {
    // reqwest's rustls has no crypto provider of its own; ring is the one
    // already in the app (iroh's). Installed once; a second install is
    // refused, which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
    // No redirects: the addresses are the ones the build was given, and a
    // reply that points elsewhere is an answer, not somewhere to go.
    let builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none());
    let builder = if embedded {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|der| reqwest::Certificate::from_der(der).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        builder.tls_certs_only(roots)
    } else {
        builder
    };
    builder.build().map_err(|e| e.to_string())
}

/// Whether calls to `base` stay private: `https`, or plain `http` to this
/// computer (tests and a local API).
fn is_private_line(base: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base) else {
        return false;
    };
    match url.scheme() {
        "https" => url.host().is_some(),
        "http" => url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }),
        _ => false,
    }
}

fn unreachable(e: impl std::fmt::Display) -> ApiError {
    ApiError::Unreachable(e.to_string())
}

impl RelayApi {
    /// The API at `base` (from build-time configuration), signing in as
    /// `client_id` ([`DESKTOP_CLIENT_ID`] or [`MOBILE_CLIENT_ID`]).
    ///
    /// # Errors
    /// When `base` is not `https` (plain `http` only to this computer: the
    /// access token rides on every call), or the HTTP client can't be made.
    pub fn new(base: &str, client_id: &'static str) -> Result<Self, String> {
        if !is_private_line(base) {
            return Err(format!("the relay API must use https, not {base:?}"));
        }
        let http = http_client()?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            client_id,
            token: None,
            http,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, format!("{}{path}", self.base));
        match &self.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    /// Send `request` and read its data from the API's envelope; a refusal
    /// reads as the contract's.
    async fn call<T: for<'de> Deserialize<'de>>(
        request: reqwest::RequestBuilder,
    ) -> Result<T, ApiError> {
        let reply = request.send().await.map_err(unreachable)?;
        let status = reply.status();
        let bytes = reply.bytes().await.map_err(unreachable)?;
        if status.is_success() {
            // A success with no body (204): there is no data to read.
            if bytes.is_empty() {
                return serde_json::from_slice::<T>(b"null").map_err(unreachable);
            }
            return serde_json::from_slice::<Envelope<T>>(&bytes)
                .map(|envelope| envelope.data)
                .map_err(unreachable);
        }
        Err(refused(status, &bytes))
    }

    /// Calls made with the [Device sign-in]'s access token.
    #[must_use]
    pub fn signed_in(mut self, token: &str) -> Self {
        self.token = Some(token.to_string());
        self
    }

    /// Start a [Device sign-in].
    ///
    /// # Errors
    /// [`ApiError`].
    pub async fn device_code(&self) -> Result<DeviceCode, ApiError> {
        // OAuth's own replies, not the API's envelope.
        let reply = self
            .request(reqwest::Method::POST, &format!("{AUTH}/device/code"))
            .json(&serde_json::json!({ "client_id": self.client_id }))
            .send()
            .await
            .map_err(unreachable)?;
        if !reply.status().is_success() {
            return Err(refused(reply.status(), b""));
        }
        reply.json().await.map_err(unreachable)
    }

    /// Ask once whether the sign-in for `device_code` was approved.
    ///
    /// # Errors
    /// [`ApiError`].
    pub async fn poll(&self, device_code: &str) -> Result<SignInPoll, ApiError> {
        let reply = self
            .request(reqwest::Method::POST, &format!("{AUTH}/device/token"))
            .json(&serde_json::json!({
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
                "device_code": device_code,
                "client_id": self.client_id,
            }))
            .send()
            .await
            .map_err(unreachable)?;
        // The sign-in's own limit and a service that is down answer without
        // an OAuth error, which would read as a code that ran out.
        let status = reply.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Ok(SignInPoll::SlowDown);
        }
        if status.is_server_error() {
            return Err(unreachable(status));
        }
        // Waiting, slowing down and refusals come as OAuth errors (400).
        let token: TokenReply = reply.json().await.map_err(unreachable)?;
        Ok(SignInPoll::from_reply(
            token.access_token.as_deref(),
            token.error.as_deref(),
        ))
    }

    /// Approve another device's [Device sign-in] code with this sign-in's
    /// token, so it signs in to the same account ([Shared sign-in],
    /// ADR-0067). The person already said yes on this device.
    ///
    /// # Errors
    /// [`ApiError`]: signed out (401), or the code is unknown, used or out of
    /// date (an OAuth error, read as [`ApiRefusal::Unavailable`]).
    pub async fn approve(&self, user_code: &str) -> Result<(), ApiError> {
        // It goes into the address: only a code's letters.
        if !kriyon_remote::authorize::sign_in_code_ok(user_code) {
            return Err(ApiError::Refused(ApiRefusal::Invalid, None));
        }
        // Looking a code up ties it to this account, and the API approves
        // only a code that is tied to the one approving it.
        let look_up = self.request(
            reqwest::Method::GET,
            &format!("{AUTH}/device?user_code={user_code}"),
        );
        let approve = self
            .request(reqwest::Method::POST, &format!("{AUTH}/device/approve"))
            .json(&serde_json::json!({ "userCode": user_code }));
        for step in [look_up, approve] {
            // OAuth-style replies, not the API's envelope.
            let status = step.send().await.map_err(unreachable)?.status();
            if !status.is_success() {
                return Err(refused(status, b""));
            }
        }
        Ok(())
    }

    /// Register this device (`device_key`: its endpoint id, hex). Safe to
    /// repeat.
    ///
    /// # Errors
    /// [`ApiError`].
    pub async fn register(
        &self,
        device_key: &str,
        name: &str,
        platform: &str,
    ) -> Result<RelayDevice, ApiError> {
        Self::call(
            self.request(reqwest::Method::POST, &format!("{RELAY}/devices"))
                .json(&serde_json::json!({
                    "deviceKey": device_key,
                    "name": name,
                    "platform": platform,
                })),
        )
        .await
    }

    /// This device's pass.
    ///
    /// # Errors
    /// [`ApiError`].
    pub async fn pass(&self, device_key: &str) -> Result<PassReply, ApiError> {
        Self::call(
            self.request(reqwest::Method::POST, &format!("{RELAY}/passes"))
                .json(&serde_json::json!({ "deviceKey": device_key })),
        )
        .await
    }

    /// The relay account's status.
    ///
    /// # Errors
    /// [`ApiError`].
    pub async fn status(&self) -> Result<RelayStatus, ApiError> {
        Self::call(self.request(reqwest::Method::GET, &format!("{RELAY}/status"))).await
    }

    /// Remove a device from the relay account.
    ///
    /// # Errors
    /// [`ApiError`].
    pub async fn remove_device(&self, device_id: &str) -> Result<(), ApiError> {
        // It goes into the path: only an id's letters (a uuid's), never
        // anything that could make it another path.
        let is_id = !device_id.is_empty()
            && device_id.len() <= 64
            && device_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !is_id {
            return Err(ApiError::Refused(ApiRefusal::Invalid, None));
        }
        Self::call::<serde_json::Value>(self.request(
            reqwest::Method::DELETE,
            &format!("{RELAY}/devices/{device_id}"),
        ))
        .await
        .map(|_| ())
    }
}

/// A fake API on localhost for tests (no real network); other crates' tests
/// reach it through the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
pub mod test_api {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// The valid pass of the contract's test vectors (fixed test keys).
    pub const TEST_PASS: &str = "kp1.AQ8eLTxLWml4h5altMPS4fCgmqX0emdZgC_5VfjcLSoUpcmdI76X-GQSf_k4NFWk8AAAAABq96SAAAAAAGr7mQA.3mxNc4BFFmxkynybdLrvh-PAaaRJYeqMYYKhri1_RRcDlTmfKolRjjyP--Kz2pvCrr0Wk2hOz0jQesqEmk1oCg";

    /// One request the fake API saw.
    #[derive(Clone, Debug)]
    pub struct Seen {
        pub line: String,
        pub authorization: Option<String>,
        pub body: String,
    }

    /// A fake API on localhost: `answer` gives the status and body for each
    /// request line (`POST /path`). Returns its base address and what it saw.
    ///
    /// # Panics
    /// When the fake can't bind localhost: a broken test machine.
    pub fn fake_api(
        answer: impl Fn(&str, &str) -> (u16, String) + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let line = line
                    .trim()
                    .rsplit_once(' ')
                    .map_or(String::new(), |(l, _)| l.to_string());
                let (mut length, mut authorization) = (0, None);
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                    let (name, value) = header.split_once(':').unwrap_or(("", ""));
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap_or(0),
                        "authorization" => authorization = Some(value.trim().to_string()),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let body = String::from_utf8_lossy(&body).into_owned();
                let (status, reply) = answer(&line, &body);
                log.lock().expect("log").push(Seen {
                    line,
                    authorization,
                    body,
                });
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, seen)
    }

    /// Run `f` to its end on a runtime of its own.
    ///
    /// # Panics
    /// When the runtime can't be made.
    pub fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(f)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::test_api::{fake_api, run, TEST_PASS};
    use super::*;

    const KEY: &str = "a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f0";

    #[test]
    fn a_sign_in_goes_on_when_polling_is_slowed_or_the_service_is_down() {
        // The sign-in's own limit answers without an OAuth error.
        let (base, _) = fake_api(|_, _| {
            (
                429,
                r#"{"message":"Too many requests. Please try again later."}"#.into(),
            )
        });
        let slowed = RelayApi::new(&base, DESKTOP_CLIENT_ID).expect("api");
        assert_eq!(run(slowed.poll("dc")), Ok(SignInPoll::SlowDown));

        let (base, _) = fake_api(|_, _| (503, r#"{"message":"Unavailable"}"#.into()));
        let down = RelayApi::new(&base, DESKTOP_CLIENT_ID).expect("api");
        assert!(matches!(
            run(down.poll("dc")),
            Err(ApiError::Unreachable(_))
        ));
    }

    #[test]
    fn device_sign_in_starts_and_polls_until_approved() {
        let polls = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&polls);
        let (base, seen) = fake_api(move |line, _| {
            match line {
            "POST /api/v1/admin/auth/device/code" => (
                200,
                r#"{"device_code":"dc","user_code":"ABCD1234","verification_uri":"https://example.test/device","verification_uri_complete":"https://example.test/device?code=ABCD1234","expires_in":600,"interval":5}"#.into(),
            ),
            "POST /api/v1/admin/auth/device/token" => {
                let mut n = counted.lock().expect("n");
                *n += 1;
                match *n {
                    1 => (400, r#"{"error":"authorization_pending"}"#.into()),
                    2 => (400, r#"{"error":"slow_down"}"#.into()),
                    _ => (200, r#"{"access_token":"tok","token_type":"Bearer"}"#.into()),
                }
            }
            _ => (404, "{}".into()),
        }
        });
        run(async {
            let api = RelayApi::new(&base, DESKTOP_CLIENT_ID).expect("api");
            let code = api.device_code().await.expect("code");
            assert_eq!(code.user_code, "ABCD1234");
            assert_eq!(code.interval, 5);
            assert_eq!(api.poll("dc").await, Ok(SignInPoll::Pending));
            assert_eq!(api.poll("dc").await, Ok(SignInPoll::SlowDown));
            assert_eq!(api.poll("dc").await, Ok(SignInPoll::Token("tok".into())));
        });
        let seen = seen.lock().expect("seen").clone();
        assert!(
            seen[0].body.contains(r#""client_id":"kriyon-desktop""#),
            "{:?}",
            seen[0]
        );
        assert!(seen[1]
            .body
            .contains("urn:ietf:params:oauth:grant-type:device_code"));
        assert!(seen[1].body.contains(r#""device_code":"dc""#));
    }

    #[test]
    fn the_built_in_roots_make_a_client_as_on_android() {
        assert!(
            webpki_root_certs::TLS_SERVER_ROOT_CERTS.len() > 100,
            "the whole Mozilla set"
        );
        super::client_with_roots(true).expect("a client with them alone");
    }

    #[test]
    fn the_pass_comes_back_exactly_as_the_api_sent_it() {
        let reply = format!(
            r#"{{"data":{{"pass":"{TEST_PASS}","expiresAt":"2026-11-17T00:00:00.000Z","renewAfter":"2026-11-15T00:00:00.000Z","relayUrl":"https://relay.example.test/"}},"meta":{{}}}}"#
        );
        let (base, seen) = fake_api(move |line, _| match line {
            "POST /api/v1/kriyon-relay/passes" => (200, reply.clone()),
            _ => (404, "{}".into()),
        });
        let got = run(async {
            RelayApi::new(&base, DESKTOP_CLIENT_ID)
                .expect("api")
                .signed_in("tok")
                .pass(KEY)
                .await
        })
        .expect("pass");
        assert_eq!(got.pass, TEST_PASS, "carried untouched");
        assert_eq!(got.renew_after, "2026-11-15T00:00:00.000Z");
        let seen = seen.lock().expect("seen").clone();
        assert_eq!(seen[0].authorization.as_deref(), Some("Bearer tok"));
        assert!(seen[0].body.contains(&format!(r#""deviceKey":"{KEY}""#)));
    }

    #[test]
    fn a_refusal_reads_as_the_contracts_refusal() {
        let (base, _) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/passes" => (
                402,
                r#"{"error":{"code":"RELAY_NO_SUBSCRIPTION","message":"x","details":null}}"#.into(),
            ),
            "GET /api/v1/kriyon-relay/status" => (401, "{}".into()),
            _ => (404, "{}".into()),
        });
        run(async {
            let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
                .expect("api")
                .signed_in("tok");
            // Its words are the contract's, not the body's.
            assert_eq!(
                api.pass(KEY).await,
                Err(ApiError::Refused(ApiRefusal::NoSubscription, None))
            );
            assert_eq!(
                api.status().await,
                Err(ApiError::Refused(ApiRefusal::SignedOut, None))
            );
        });
    }

    #[test]
    fn the_device_limit_and_the_daily_limit_come_with_the_apis_own_words() {
        const PACKAGE: &str = "You've used all 25 devices in your package. Remove one to add another. Need more than 25 devices per person? Contact us.";
        const DAILY: &str = "You've added 30 devices today. Try again tomorrow.";
        let (base, _) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/passes" => (
                409,
                format!(
                    r#"{{"error":{{"code":"RELAY_DEVICE_LIMIT","message":"{PACKAGE}","details":null}}}}"#
                ),
            ),
            "POST /api/v1/kriyon-relay/devices" => (
                429,
                format!(
                    r#"{{"error":{{"code":"RATE_LIMITED","message":"{DAILY}","details":null}}}}"#
                ),
            ),
            // Something in front of the API answered: no envelope.
            "GET /api/v1/kriyon-relay/status" => (429, "slow down".into()),
            _ => (404, "{}".into()),
        });
        run(async {
            let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
                .expect("api")
                .signed_in("tok");
            assert_eq!(
                api.pass(KEY).await,
                Err(ApiError::Refused(
                    ApiRefusal::DeviceLimit,
                    Some(PACKAGE.into())
                ))
            );
            assert_eq!(
                api.register(KEY, "Mac", "macos").await,
                Err(ApiError::Refused(
                    ApiRefusal::RateLimited,
                    Some(DAILY.into())
                ))
            );
            assert_eq!(
                api.status().await,
                Err(ApiError::Refused(ApiRefusal::RateLimited, None))
            );
        });
    }

    #[test]
    fn the_status_says_a_plan_without_a_limit_and_the_daily_limit_on_new_devices() {
        let (base, _) = fake_api(|_, _| {
            (
                200,
                r#"{"data":{"subscription":null,"devices":[],"deviceLimit":null,"newDeviceLimitReached":true,"blocked":false},"meta":{}}"#.into(),
            )
        });
        run(async {
            let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
                .expect("api")
                .signed_in("tok");
            let status = api.status().await.expect("status reads");
            assert_eq!(status.device_limit, None, "no limit");
            assert!(status.new_device_limit_reached);
            assert_eq!(
                serde_json::to_value(&status).expect("json")["newDeviceLimitReached"],
                true,
                "as the settings read it"
            );
        });
    }

    #[test]
    fn status_registration_and_removal_speak_the_envelope() {
        let (base, seen) = fake_api(|line, _| {
            match line {
            "GET /api/v1/kriyon-relay/status" => (
                200,
                r#"{"data":{"subscription":{"state":"active","plan":"monthly","paidUntil":"2026-12-13T00:00:00.000Z"},"devices":[{"deviceId":"d1","deviceKey":"k","name":"Mac","platform":"macos","lastPassAt":null}],"deviceLimit":10,"blocked":false},"meta":{}}"#.into(),
            ),
            "POST /api/v1/kriyon-relay/devices" => (
                200,
                r#"{"data":{"deviceId":"d1","deviceKey":"k","name":"Mac","platform":"macos"},"meta":{}}"#.into(),
            ),
            "DELETE /api/v1/kriyon-relay/devices/d1" => (200, r#"{"data":null,"meta":{}}"#.into()),
            _ => (404, "{}".into()),
        }
        });
        run(async {
            let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
                .expect("api")
                .signed_in("tok");
            let status = api.status().await.expect("status");
            assert_eq!(status.device_limit, Some(10));
            // An API from before the daily limit doesn't send the field.
            assert!(!status.new_device_limit_reached);
            let subscription = status.subscription.expect("subscribed");
            assert_eq!(subscription.state, "active");
            // Nor does one from before free trials were told apart.
            assert!(!subscription.on_trial);
            assert_eq!(status.devices[0].device_id, "d1");
            assert_eq!(
                api.register(KEY, "Mac", "macos")
                    .await
                    .expect("registered")
                    .device_id,
                "d1"
            );
            api.remove_device("d1").await.expect("removed");
        });
        let seen = seen.lock().expect("seen").clone();
        assert!(seen[1].body.contains(r#""platform":"macos""#));
        assert_eq!(seen[2].line, "DELETE /api/v1/kriyon-relay/devices/d1");
    }

    #[test]
    fn an_api_over_plain_http_is_refused_unless_it_is_on_this_computer() {
        for base in [
            "https://api.example.com",
            "http://127.0.0.1:8080",
            "http://localhost:3000/",
            "http://[::1]:9000",
        ] {
            assert!(RelayApi::new(base, DESKTOP_CLIENT_ID).is_ok(), "{base}");
        }
        for base in [
            "http://api.example.com",
            "http://192.168.1.10:8080",
            "ftp://api.example.com",
            "api.example.com",
            "",
        ] {
            assert!(RelayApi::new(base, DESKTOP_CLIENT_ID).is_err(), "{base}");
        }
    }

    #[test]
    fn a_device_id_that_is_not_an_id_never_reaches_the_api() {
        let (base, seen) = fake_api(|_, _| (200, r#"{"data":null,"meta":{}}"#.into()));
        let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
            .expect("api")
            .signed_in("tok");
        for bad in ["", "../status", "d1/x", "d1?x=1", "d 1", "%2e%2e"] {
            assert_eq!(
                run(api.remove_device(bad)),
                Err(ApiError::Refused(ApiRefusal::Invalid, None)),
                "{bad:?}"
            );
        }
        assert!(seen.lock().expect("seen").is_empty());
    }

    #[test]
    fn an_api_that_is_not_there_is_unreachable_not_a_refusal() {
        let api = RelayApi::new("http://127.0.0.1:1", DESKTOP_CLIENT_ID).expect("api");
        assert!(matches!(run(api.status()), Err(ApiError::Unreachable(_))));
    }

    /// Found against `BisBig`'s real API: removing a device answers 204 with
    /// no body, which read as "unreachable".
    #[test]
    fn removing_a_device_accepts_an_empty_204() {
        let (base, _) = fake_api(|_, _| (204, String::new()));
        run(async {
            let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
                .expect("api")
                .signed_in("tok");
            assert_eq!(
                api.remove_device("2b1c7a4e-0000-4000-8000-000000000001")
                    .await,
                Ok(())
            );
        });
    }

    /// Found against `BisBig`'s real API: a pending subscription has no
    /// paid-until date yet, which made the whole status unreadable.
    #[test]
    fn a_pending_subscription_without_a_paid_until_date_reads() {
        let (base, _) = fake_api(|_, _| {
            (
                200,
                r#"{"data":{"subscription":{"state":"pending","plan":"monthly","paidUntil":null},"devices":[],"deviceLimit":10,"blocked":false},"meta":{}}"#.into(),
            )
        });
        run(async {
            let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
                .expect("api")
                .signed_in("tok");
            let status = api.status().await.expect("status reads");
            let sub = status.subscription.expect("a subscription");
            assert_eq!(sub.state, "pending");
            assert_eq!(sub.paid_until, None);
        });
    }

    #[test]
    fn a_free_trial_is_told_apart_from_paid_time() {
        let (base, _) = fake_api(|_, _| {
            (
                200,
                r#"{"data":{"subscription":{"state":"active","plan":"monthly","paidUntil":"2026-12-13T00:00:00.000Z","onTrial":true},"devices":[],"deviceLimit":10,"blocked":false},"meta":{}}"#.into(),
            )
        });
        run(async {
            let api = RelayApi::new(&base, DESKTOP_CLIENT_ID)
                .expect("api")
                .signed_in("tok");
            let status = api.status().await.expect("status reads");
            // The desktop's settings read it under the API's own name.
            let shown = serde_json::to_value(&status).expect("json");
            assert_eq!(shown["subscription"]["onTrial"], true);
            assert!(status.subscription.expect("a subscription").on_trial);
        });
    }
}
