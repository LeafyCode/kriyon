//! Our relay on this computer: [Device sign-in], whether the relay is on,
//! this device's [Relay pass] and its renewal, and what went wrong. The
//! API's and website's addresses come from build-time configuration; a build
//! without them has no relay at all, and everything else works.
//!
//! Kept free of Tauri types so it is tested against a fake API; `relay_cmd`
//! wires it to the app, its endpoint and its windows.

use std::time::{Duration, Instant, SystemTime};

use kriyon_remote::relay::{parse_utc, pass_due, ApiRefusal, RelayAction, SignInPoll};
use kriyon_remote_link::RelayAccess;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::api::{ApiError, PassReply, RelayApi, RelayStatus};
use crate::share::SharedSignInEnd;
use kriyon_remote_link::keys::SecretVault;

/// Where the API (and, on the desktop, the website) are, from the app's
/// build-time configuration, and which app signs in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelaySetup {
    /// The API base (`KRIYON_RELAY_API`).
    pub api: String,
    /// The website base (`KRIYON_RELAY_WEB`), where the person subscribes;
    /// the phone has none (no buy button there).
    pub web: Option<String>,
    /// The app's client id for device sign-in.
    pub client_id: &'static str,
}

/// A configured address: present and not blank, without a trailing slash.
/// A built-in address, trimmed; none when empty or when it isn't one the
/// app may speak to (`kriyon_remote::relay::url_allowed`: https, or this
/// machine; the local network only in a debug build).
fn clean(value: Option<&str>) -> Option<String> {
    let value = value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.trim_end_matches('/').to_string())?;
    if kriyon_remote::relay::url_allowed(&value, cfg!(debug_assertions)) {
        Some(value)
    } else {
        eprintln!("kriyon: the relay address {value} isn't https: no relay");
        None
    }
}

/// The fewest seconds between two polls of a sign-in, whatever the API
/// says: a faster one would ask the API in a loop.
const MIN_POLL_S: u64 = 5;

/// How often to poll a sign-in the API asked to be polled every `asked`
/// seconds.
/// (At most every [`POLL_AT_MOST_S`]: what the API asks for is only a hint.)
fn poll_every_s(asked: u64, min: u64) -> u64 {
    asked.clamp(min, POLL_AT_MOST_S.max(min))
}

/// The longest between two polls of a sign-in (seconds), whatever the API
/// asked for or added with `slow_down`.
const POLL_AT_MOST_S: u64 = 60;

/// The longest a sign-in is waited for (seconds). Its codes last minutes;
/// a number the API made up can't be added to the clock.
const SIGN_IN_AT_MOST_S: u64 = 30 * 60;

/// How long a sign-in the API gave `expires_in_s` seconds is waited for.
fn sign_in_valid_for(expires_in_s: u64) -> std::time::Duration {
    std::time::Duration::from_secs(expires_in_s.min(SIGN_IN_AT_MOST_S))
}

impl RelaySetup {
    /// The desktop's setup: both the API and the website, or no relay.
    #[must_use]
    pub fn desktop(api: Option<&str>, web: Option<&str>) -> Option<Self> {
        Some(Self {
            api: clean(api)?,
            web: Some(clean(web)?),
            client_id: crate::api::DESKTOP_CLIENT_ID,
        })
    }

    /// The phone's setup: the API, or no relay.
    #[must_use]
    pub fn mobile(api: Option<&str>) -> Option<Self> {
        Some(Self {
            api: clean(api)?,
            web: None,
            client_id: crate::api::MOBILE_CLIENT_ID,
        })
    }

    /// Where the person subscribes, changes or cancels; none on the phone.
    #[must_use]
    pub fn subscriptions_url(&self) -> Option<String> {
        // `module`: the relay's own buy page (the contract, "Buying");
        // without it the page lists every product.
        self.web
            .as_ref()
            .map(|web| format!("{web}/subscriptions?module=kriyon_relay"))
    }
}

/// This computer as the relay account knows it.
#[derive(Clone, Debug)]
pub struct ThisDevice {
    /// Its endpoint id, hex.
    pub key_hex: String,
    pub name: String,
    pub platform: &'static str,
}

/// What is kept in the keychain.
#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
struct Saved {
    /// The [Device sign-in]'s access token.
    token: Option<String>,
    /// Whether the person turned the relay on.
    on: bool,
    /// The newest pass.
    pass: Option<PassReply>,
}

/// The token and the pass are credentials: a debug print never shows them.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved")
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("on", &self.on)
            .field("pass", &self.pass)
            .finish()
    }
}

/// How long the contract's limits run: on adding and on removing devices, and
/// on fetching passes.
const HOURLY_LIMIT: Duration = Duration::from_hours(1);
const PASS_LIMIT: Duration = Duration::from_mins(1);

/// The least time between two reads of the status because the relay keeps
/// this device out: iroh tries again every few seconds, each try is refused
/// anew, and a blocked account would otherwise ask for as long as the app
/// runs. The settings read the status themselves when opened.
const ASK_WHY_EVERY: Duration = Duration::from_mins(10);

/// A signed-in call to the API: each has limits of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiCall {
    Status,
    Pass,
    AddDevice,
    RemoveDevice,
}

/// The relay refused the account and nothing says why: true whether it is
/// catching up or has a reason this build doesn't know.
const NOT_LET_IN: &str = "Our relay hasn't let this device in yet. Kriyon keeps trying";

/// What went wrong last, as the person sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayProblem {
    /// The API refused; with its own words, where the contract has them
    /// shown as they are (`ApiError::Refused`).
    Api(ApiRefusal, Option<String>),
    /// The API said to slow down on `call`, at `at`; with its own words, as
    /// in `Api`.
    SlowDown {
        call: ApiCall,
        at: SystemTime,
        words: Option<String>,
    },
    /// The relay refused.
    Relay(RelayAction),
    /// The relay refused the account, for the reason its status gives. `None`:
    /// the status gives none, or couldn't be read. A person who subscribed
    /// again is on the relay's block list until it next reads it, and iroh
    /// keeps trying.
    KeptOut(Option<ApiRefusal>),
    /// The person said no in the browser.
    SignInDenied,
    /// The code ran out before it was approved.
    SignInExpired,
}

/// Which kind of thing went wrong: what the settings decide by (after
/// `SignInExpired` a new code is the way on), never the words of
/// `problem`, which are for reading only.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ProblemKind {
    Api,
    Relay,
    SignInDenied,
    SignInExpired,
}

impl RelayProblem {
    /// Its kind, for the settings to decide by.
    #[must_use]
    pub fn kind(&self) -> ProblemKind {
        match self {
            Self::Api(..) | Self::SlowDown { .. } => ProblemKind::Api,
            Self::Relay(_) | Self::KeptOut(_) => ProblemKind::Relay,
            Self::SignInDenied => ProblemKind::SignInDenied,
            Self::SignInExpired => ProblemKind::SignInExpired,
        }
    }

    /// Whether `status` shows this no longer holds: the package has room
    /// again, or a new device may be added again (`status` was just answered, at
    /// `now`). A "slow down" ends by the limits of its call: the reply doesn't
    /// say which one it was, and the status tells only the day's. Every other
    /// problem ends with what caused it (a pass that came, a new sign-in).
    fn settled_by(&self, status: &RelayStatus, now: SystemTime) -> bool {
        match self {
            Self::Api(ApiRefusal::DeviceLimit, _) => status
                .device_limit
                .is_none_or(|limit| status.devices.len() < limit as usize),
            Self::SlowDown { call, at, .. } => {
                let past = |limit| now.duration_since(*at).is_ok_and(|time| time >= limit);
                match call {
                    ApiCall::Status => true,
                    ApiCall::Pass => past(PASS_LIMIT),
                    ApiCall::AddDevice => past(HOURLY_LIMIT) && !status.new_device_limit_reached,
                    ApiCall::RemoveDevice => past(HOURLY_LIMIT),
                }
            }
            _ => false,
        }
    }

    /// The message the person sees.
    #[must_use]
    pub fn message(&self) -> String {
        let text = match self {
            Self::Api(refusal, words) => {
                return refusal.shown(words.as_deref()).unwrap_or_else(|| {
                    match refusal {
                        ApiRefusal::Unavailable => {
                            "Can't reach our relay's service. Try again later"
                        }
                        _ => "Our relay's service turned down a request from Kriyon",
                    }
                    .to_string()
                });
            }
            Self::SlowDown { words, .. } => {
                return Self::Api(ApiRefusal::RateLimited, words.clone()).message();
            }
            Self::KeptOut(Some(refusal)) => return Self::Api(*refusal, None).message(),
            Self::KeptOut(None) => NOT_LET_IN,
            Self::Relay(action) => match action {
                RelayAction::Renew => {
                    "Our relay turned down this computer's pass. Getting a new one"
                }
                RelayAction::CheckStatus => NOT_LET_IN,
                RelayAction::Removed => "This device was removed from your relay account",
                // The relay's own ceiling, or this device's open links:
                // neither is the package's device limit, so no number here.
                RelayAction::RetryLater => {
                    "Too many of your devices, or too many links from this one, are \
                     connected through our relay. Kriyon tries again later"
                }
                RelayAction::Report => {
                    "Our relay refused this computer's pass, and a new pass won't help. \
                     Please report this"
                }
            },
            Self::SignInDenied => "Sign-in was turned down in the browser",
            Self::SignInExpired => "The sign-in code ran out. Start again",
        };
        text.to_string()
    }
}

/// A [Device sign-in] in progress.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SignInView {
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    #[serde(skip)]
    device_code: String,
    #[serde(skip)]
    interval_s: u64,
    #[serde(skip)]
    expires_in_s: u64,
}

impl SignInView {
    /// The code this sign-in is polled with; never shown.
    #[must_use]
    pub fn device_code(&self) -> &str {
        &self.device_code
    }
}

/// Whether the app may read the account again without the person asking.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AccountRead {
    #[default]
    Open,
    /// The last read was told to slow down. A "slow down" for another call,
    /// still shown as the `problem`, doesn't count.
    SlowDown,
}

/// The relay as the settings show it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RelayView {
    /// Whether this build has a relay at all.
    pub available: bool,
    pub signed_in: bool,
    pub on: bool,
    pub sign_in: Option<SignInView>,
    pub problem: Option<String>,
    /// The kind of `problem`: what the settings decide by, never its words.
    pub problem_kind: Option<ProblemKind>,
    pub account_read: AccountRead,
    /// When the pass in hand expires (Unix seconds).
    pub pass_expires_at: Option<u64>,
}

#[derive(Default)]
struct State {
    saved: Option<Saved>,
    sign_in: Option<SignInView>,
    problem: Option<RelayProblem>,
    account_read: AccountRead,
    /// When the status was last read to learn why the relay refused.
    asked_why: Option<Instant>,
    /// Counts what ends a refusal of the relay's (let in, a new pass, turned
    /// off, signed out or in), so that a status read for one that is over
    /// changes nothing.
    refusals_ended: u64,
}

/// The words for a call that didn't give its answer.
fn error_text(error: &ApiError) -> String {
    match error {
        ApiError::Refused(refusal, words) => RelayProblem::Api(*refusal, words.clone()).message(),
        ApiError::Unreachable(_) => RelayProblem::Api(ApiRefusal::Unavailable, None).message(),
    }
}

/// Our relay, one per app.
pub struct RelayRuntime {
    setup: Option<RelaySetup>,
    vault: Box<dyn SecretVault>,
    state: Mutex<State>,
    /// The fewest seconds between two sign-in polls ([`MIN_POLL_S`]).
    min_poll_s: u64,
}

impl RelayRuntime {
    /// The relay for `setup` (none: hidden), its secrets kept in `vault`.
    #[must_use]
    pub fn new(setup: Option<RelaySetup>, vault: Box<dyn SecretVault>) -> Self {
        Self {
            setup,
            vault,
            state: Mutex::new(State::default()),
            min_poll_s: MIN_POLL_S,
        }
    }

    /// The same, polling a sign-in as often as the fake API says: for tests.
    #[cfg(test)]
    fn polling_fast(mut self) -> Self {
        self.min_poll_s = 0;
        self
    }

    /// Where the person subscribes; `None` without a relay.
    #[must_use]
    pub fn subscriptions_url(&self) -> Option<String> {
        self.setup.as_ref().and_then(RelaySetup::subscriptions_url)
    }

    /// What the keychain holds; `None` when it can't be read now (locked,
    /// or access refused), which is never taken for "nothing kept".
    fn load(&self) -> Option<Saved> {
        match self.vault.read() {
            // An item that doesn't read as ours is left as if empty.
            Ok(Some(bytes)) => Some(serde_json::from_slice(&bytes).unwrap_or_default()),
            Ok(None) => Some(Saved::default()),
            Err(e) => {
                eprintln!("kriyon: can't read the relay sign-in from the keychain: {e}");
                None
            }
        }
    }

    /// Change what is kept, and keep it if it changed. While the keychain
    /// can't be read, the change is made to an empty copy and not kept, so
    /// an unreadable keychain never loses the sign-in.
    async fn with_saved<R>(&self, change: impl FnOnce(&mut Saved) -> R) -> R {
        let mut state = self.state.lock().await;
        if state.saved.is_none() {
            state.saved = self.load();
        }
        let Some(saved) = state.saved.as_mut() else {
            return change(&mut Saved::default());
        };
        let before = saved.clone();
        let result = change(saved);
        if *saved != before {
            let kept = if *saved == Saved::default() {
                self.vault.remove()
            } else {
                serde_json::to_vec(saved)
                    .map_err(|e| e.to_string())
                    .and_then(|bytes| self.vault.write(&bytes))
            };
            if let Err(e) = kept {
                eprintln!("kriyon: can't keep the relay sign-in in the keychain: {e}");
            }
        }
        result
    }

    async fn saved(&self) -> Saved {
        self.with_saved(|saved| saved.clone()).await
    }

    /// What went wrong last, if it still stands.
    pub async fn problem(&self) -> Option<RelayProblem> {
        self.state.lock().await.problem.clone()
    }

    async fn set_problem(&self, problem: Option<RelayProblem>) {
        self.state.lock().await.problem = problem;
    }

    fn api(&self, token: Option<&str>) -> Result<RelayApi, String> {
        let setup = self.setup.as_ref().ok_or("This build has no relay")?;
        let api = RelayApi::new(&setup.api, setup.client_id)?;
        Ok(match token {
            Some(token) => api.signed_in(token),
            None => api,
        })
    }

    /// The API, signed in.
    async fn signed_in_api(&self) -> Result<RelayApi, String> {
        let token = self.saved().await.token.ok_or("Sign in first")?;
        self.api(Some(&token))
    }

    /// The API ended this sign-in: forget the token. The pass in hand still
    /// works until it expires.
    async fn signed_out(&self) {
        self.with_saved(|saved| saved.token = None).await;
        self.set_problem(Some(RelayProblem::Api(ApiRefusal::SignedOut, None)))
            .await;
    }

    /// `call` got through, so a "slow down" it met before is over.
    async fn answered(&self, call: ApiCall) {
        self.state.lock().await.problem.take_if(
            |problem| matches!(problem, RelayProblem::SlowDown { call: slowed, .. } if *slowed == call),
        );
    }

    /// Note what `call` was refused with, to show it.
    async fn refused(&self, call: ApiCall, error: &ApiError) {
        match error {
            ApiError::Refused(ApiRefusal::SignedOut, _) => self.signed_out().await,
            ApiError::Refused(ApiRefusal::RateLimited, words) => {
                let mut state = self.state.lock().await;
                // One for the status is over with the next read, so it never
                // takes the place of a problem that would stay.
                if call != ApiCall::Status || state.problem.is_none() {
                    state.problem = Some(RelayProblem::SlowDown {
                        call,
                        at: SystemTime::now(),
                        words: words.clone(),
                    });
                }
            }
            // Whoever read the status shows this: kept, it would take the
            // place of what the relay said, and nothing would end it.
            ApiError::Refused(..) if call == ApiCall::Status => {}
            ApiError::Refused(refusal, words) => {
                self.set_problem(Some(RelayProblem::Api(*refusal, words.clone())))
                    .await;
            }
            // Keep the pass in hand: it has up to three days left.
            ApiError::Unreachable(_) => {}
        }
    }

    /// Fetch this device's pass, registering it first when `register` or
    /// when the API doesn't know it, and keep it.
    async fn fetch_pass(&self, device: &ThisDevice, register: bool) -> Result<(), ApiError> {
        let signed_out = || ApiError::Refused(ApiRefusal::SignedOut, None);
        let token = self.saved().await.token.ok_or_else(signed_out)?;
        let api = self.api(Some(&token)).map_err(|_| signed_out())?;
        let register_now = || async {
            let result = api
                .register(&device.key_hex, &device.name, device.platform)
                .await;
            if result.is_ok() {
                self.answered(ApiCall::AddDevice).await;
            }
            result.map_err(|error| (ApiCall::AddDevice, error))
        };
        let pass_now = || async {
            api.pass(&device.key_hex)
                .await
                .map_err(|error| (ApiCall::Pass, error))
        };
        let fetched = async {
            if register {
                register_now().await?;
            }
            match pass_now().await {
                Err((_, ApiError::Refused(ApiRefusal::DeviceUnknown, _))) if !register => {
                    register_now().await?;
                    pass_now().await
                }
                other => other,
            }
        }
        .await;
        match fetched {
            Ok(reply) => {
                // Kept only for the sign-in it was fetched with: the person
                // may have signed out while it was on its way.
                let kept = self
                    .with_saved(|saved| {
                        let same = saved.token.as_deref() == Some(token.as_str());
                        if same {
                            saved.pass = Some(reply);
                        }
                        same
                    })
                    .await;
                if !kept {
                    return Err(signed_out());
                }
                let mut state = self.state.lock().await;
                state.refusals_ended += 1;
                state.problem = None;
                Ok(())
            }
            Err((call, error)) => {
                self.refused(call, &error).await;
                Err(error)
            }
        }
    }

    /// Where things stand.
    pub async fn view(&self) -> RelayView {
        let saved = self.saved().await;
        let state = self.state.lock().await;
        RelayView {
            available: self.setup.is_some(),
            signed_in: saved.token.is_some(),
            on: saved.on,
            sign_in: state.sign_in.clone(),
            problem: state.problem.as_ref().map(RelayProblem::message),
            problem_kind: state.problem.as_ref().map(RelayProblem::kind),
            account_read: state.account_read,
            pass_expires_at: saved.pass.and_then(|pass| parse_utc(&pass.expires_at)),
        }
    }

    /// Start a [Device sign-in]: the code to show and the page to open.
    ///
    /// # Errors
    /// Without a relay, or when the API refuses or can't be reached.
    pub async fn start_sign_in(&self) -> Result<SignInView, String> {
        let code = self
            .api(None)?
            .device_code()
            .await
            .map_err(|e| error_text(&e))?;
        let view = SignInView {
            user_code: code.user_code,
            verification_uri: code.verification_uri,
            verification_uri_complete: code.verification_uri_complete,
            device_code: code.device_code,
            interval_s: code.interval,
            expires_in_s: code.expires_in,
        };
        let mut state = self.state.lock().await;
        state.sign_in = Some(view.clone());
        state.problem = None;
        Ok(view)
    }

    /// Whether `device_code`'s sign-in is still the one in progress.
    async fn still_signing_in(&self, device_code: &str) -> bool {
        self.state
            .lock()
            .await
            .sign_in
            .as_ref()
            .is_some_and(|flow| flow.device_code == device_code)
    }

    /// End `device_code`'s sign-in, with `problem` when it failed.
    async fn end_sign_in(&self, device_code: &str, problem: Option<RelayProblem>) {
        let mut state = self.state.lock().await;
        if state
            .sign_in
            .as_ref()
            .is_some_and(|flow| flow.device_code == device_code)
        {
            state.sign_in = None;
            state.problem = problem;
        }
    }

    /// Keep `token` and end `device_code`'s sign-in, both under the state's
    /// lock, if that sign-in is still the one in progress: `false` when it
    /// was cancelled or replaced meanwhile, and nothing is kept.
    async fn keep_token(&self, device_code: &str, token: String) -> bool {
        let mut state = self.state.lock().await;
        if state
            .sign_in
            .as_ref()
            .is_none_or(|flow| flow.device_code != device_code)
        {
            return false;
        }
        state.sign_in = None;
        state.problem = None;
        state.refusals_ended += 1;
        if state.saved.is_none() {
            state.saved = self.load();
        }
        let saved = state.saved.get_or_insert_with(Saved::default);
        saved.token = Some(token);
        let kept = serde_json::to_vec(&*saved)
            .map_err(|e| e.to_string())
            .and_then(|bytes| self.vault.write(&bytes));
        if let Err(e) = kept {
            eprintln!("kriyon: can't keep the relay sign-in in the keychain: {e}");
        }
        true
    }

    /// Ask until the sign-in `device_code` (from [`Self::start_sign_in`]) is
    /// approved, refused, runs out or is replaced; then register this device,
    /// fetch its pass and turn the relay on.
    /// Returns whether it signed in.
    pub async fn wait_for_sign_in(&self, device: &ThisDevice, device_code: &str) -> bool {
        let flow = self.state.lock().await.sign_in.clone();
        let Some(flow) = flow.filter(|flow| flow.device_code == device_code) else {
            return false;
        };
        let Ok(api) = self.api(None) else {
            return false;
        };
        let code = flow.device_code.as_str();
        let deadline = std::time::Instant::now() + sign_in_valid_for(flow.expires_in_s);
        let mut interval = poll_every_s(flow.interval_s, self.min_poll_s);
        loop {
            if std::time::Instant::now() >= deadline {
                self.end_sign_in(code, Some(RelayProblem::SignInExpired))
                    .await;
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            if !self.still_signing_in(code).await {
                return false;
            }
            let problem = match api.poll(code).await {
                Ok(SignInPoll::Token(token)) => {
                    // Kept only if this sign-in is still the one in
                    // progress: one cancelled (or signed out of) while the
                    // token was on its way keeps nothing.
                    if !self.keep_token(code, token).await {
                        return false;
                    }
                    // Signing in is setting the relay up (ADR-0067): register,
                    // fetch the pass and turn it on. Without a subscription it
                    // stays off and the problem says why; signed in either way.
                    if self.fetch_pass(device, true).await.is_ok() {
                        self.with_saved(|saved| saved.on = saved.token.is_some())
                            .await;
                    }
                    return true;
                }
                Ok(SignInPoll::Pending) | Err(ApiError::Unreachable(_)) => continue,
                Ok(SignInPoll::SlowDown) => {
                    // RFC 8628 §3.5: five seconds more from now on.
                    interval = poll_every_s(interval.saturating_add(5), self.min_poll_s);
                    continue;
                }
                Ok(SignInPoll::Denied) => RelayProblem::SignInDenied,
                Ok(SignInPoll::Expired) => RelayProblem::SignInExpired,
                Err(ApiError::Refused(refusal, words)) => RelayProblem::Api(refusal, words),
            };
            self.end_sign_in(code, Some(problem)).await;
            return false;
        }
    }

    /// [`Self::wait_for_sign_in`] for the sign-in in progress now; `false`
    /// when there is none.
    pub async fn wait_for_current_sign_in(&self, device: &ThisDevice) -> bool {
        let code = self
            .state
            .lock()
            .await
            .sign_in
            .as_ref()
            .map(|flow| flow.device_code.clone());
        match code {
            Some(code) => self.wait_for_sign_in(device, &code).await,
            None => false,
        }
    }

    /// Stop the sign-in in progress.
    pub async fn cancel_sign_in(&self) {
        self.state.lock().await.sign_in = None;
    }

    /// Forget the sign-in and the pass; the relay goes off.
    ///
    /// # Errors
    /// Why the keychain couldn't be written.
    pub async fn sign_out(&self) -> Result<(), String> {
        let mut state = self.state.lock().await;
        self.vault.remove()?;
        *state = State {
            saved: Some(Saved::default()),
            refusals_ended: state.refusals_ended + 1,
            ..State::default()
        };
        Ok(())
    }

    /// Turn the relay on (register this device and fetch its pass) or off.
    /// Returns the relay to use now: `None` when off.
    ///
    /// # Errors
    /// Not signed in, or the API refused (in the contract's words).
    pub async fn set_on(
        &self,
        on: bool,
        device: &ThisDevice,
    ) -> Result<Option<RelayAccess>, String> {
        if !on {
            self.with_saved(|saved| saved.on = false).await;
            self.relay_let_in().await;
            return Ok(None);
        }
        if self.saved().await.token.is_none() {
            return Err("Sign in first".into());
        }
        self.fetch_pass(device, true)
            .await
            .map_err(|e| error_text(&e))?;
        self.with_saved(|saved| saved.on = saved.token.is_some())
            .await;
        Ok(self.access().await.map(|(access, _)| access))
    }

    /// The relay to use and when its pass expires (Unix seconds): `None`
    /// while off or without a pass.
    pub async fn access(&self) -> Option<(RelayAccess, u64)> {
        let saved = self.saved().await;
        let pass = saved.pass.filter(|_| saved.on)?;
        // A relay that isn't https (or this machine) is never spoken to.
        if !kriyon_remote::relay::url_allowed(&pass.relay_url, cfg!(debug_assertions)) {
            return None;
        }
        let url = pass.relay_url.parse().ok()?;
        let expires = parse_utc(&pass.expires_at)?;
        Some((
            RelayAccess {
                url,
                pass: pass.pass,
            },
            expires,
        ))
    }

    /// Whether [`Self::renew`] would fetch at `now_s` (`force`: the relay
    /// said the pass is out of date): signed in, the relay on, and a pass
    /// due. Asked before this device is (its key read), so the keychain is
    /// read only when a pass is fetched.
    pub async fn may_renew(&self, now_s: u64, force: bool) -> bool {
        let saved = self.saved().await;
        if !saved.on || saved.token.is_none() {
            return false;
        }
        let renew_after = saved
            .pass
            .as_ref()
            .and_then(|pass| parse_utc(&pass.renew_after));
        force || pass_due(now_s, renew_after)
    }

    /// Fetch a new pass when one is due (`force`: now, after the relay said
    /// the pass is out of date). Returns whether a new one came. Keeps the
    /// pass in hand when the API can't be reached.
    pub async fn renew(&self, now_s: u64, device: &ThisDevice, force: bool) -> bool {
        let saved = self.saved().await;
        if !saved.on || saved.token.is_none() {
            return false;
        }
        let renew_after = saved
            .pass
            .as_ref()
            .and_then(|pass| parse_utc(&pass.renew_after));
        if !force && !pass_due(now_s, renew_after) {
            return false;
        }
        self.fetch_pass(device, false).await.is_ok()
    }

    /// The relay account's subscription and devices. A device or daily limit
    /// they show is over is no longer the problem.
    ///
    /// # Errors
    /// Not signed in, or the API refused or can't be reached.
    pub async fn account(&self) -> Result<RelayStatus, String> {
        let result = self.signed_in_api().await?.status().await;
        self.state.lock().await.account_read = match &result {
            Err(ApiError::Refused(ApiRefusal::RateLimited, _)) => AccountRead::SlowDown,
            _ => AccountRead::Open,
        };
        match &result {
            Ok(status) => {
                let now = SystemTime::now();
                let mut state = self.state.lock().await;
                state
                    .problem
                    .take_if(|problem| problem.settled_by(status, now));
                if let Some(RelayProblem::KeptOut(why)) = &mut state.problem {
                    *why = status.refusal();
                }
            }
            Err(error) => self.refused(ApiCall::Status, error).await,
        }
        result.map_err(|e| error_text(&e))
    }

    /// Remove a device from the relay account.
    ///
    /// # Errors
    /// Not signed in, or the API refused or can't be reached.
    pub async fn remove_device(&self, device_id: &str) -> Result<(), String> {
        let result = self.signed_in_api().await?.remove_device(device_id).await;
        match &result {
            Ok(()) => self.answered(ApiCall::RemoveDevice).await,
            Err(error) => self.refused(ApiCall::RemoveDevice, error).await,
        }
        result.map_err(|e| error_text(&e))
    }

    /// Sign a paired device in to this computer's relay account by approving
    /// its `user_code` ([Shared sign-in], ADR-0067), once the person said yes.
    pub async fn approve_for_device(&self, user_code: &str) -> SharedSignInEnd {
        let Ok(api) = self.signed_in_api().await else {
            return SharedSignInEnd::HostSignedOut;
        };
        match api.approve(user_code).await {
            Ok(()) => SharedSignInEnd::Approved,
            Err(ApiError::Refused(ApiRefusal::SignedOut, _)) => {
                self.signed_out().await;
                SharedSignInEnd::HostSignedOut
            }
            Err(ApiError::Refused(ApiRefusal::RateLimited, _)) => SharedSignInEnd::SlowDown,
            Err(_) => SharedSignInEnd::Failed,
        }
    }

    /// The relay refused this device: remember why. Returns whether a new
    /// pass would help.
    pub async fn relay_refused(&self, action: RelayAction) -> bool {
        // Read from the keychain if it wasn't yet.
        self.saved().await;
        let ended = {
            // Under one lock: turning the relay off or signing out either
            // comes first, and this says nothing, or comes after and ends
            // what is said here.
            let mut state = self.state.lock().await;
            let Some(saved) = state.saved.as_ref().filter(|saved| saved.on) else {
                // Off or signed out: the endpoint closes a moment later.
                return false;
            };
            if saved.token.is_none() {
                // The API ended the sign-in, so no new pass can come: say
                // what would bring one.
                state.problem = Some(RelayProblem::Api(ApiRefusal::SignedOut, None));
                return false;
            }
            if action != RelayAction::CheckStatus {
                state.problem = Some(RelayProblem::Relay(action));
                return action == RelayAction::Renew;
            }
            state.refusals_ended
        };
        self.ask_why(ended).await;
        false
    }

    /// The relay refused the account: read its status, and say what that
    /// says; at most once every [`ASK_WHY_EVERY`]. `ended`: the count of
    /// refusals ended when this one came.
    async fn ask_why(&self, ended: u64) {
        let ask = {
            let mut state = self.state.lock().await;
            let ask = state
                .asked_why
                .is_none_or(|at| at.elapsed() >= ASK_WHY_EVERY);
            if ask {
                state.asked_why = Some(Instant::now());
            }
            ask
        };
        // Asked here, not through `account`: nobody asked to see the account,
        // so an API that is down or says to slow down is not the problem.
        let status = match self.signed_in_api().await {
            Ok(api) if ask => Some(api.status().await),
            _ => None,
        };
        let mut state = self.state.lock().await;
        if state.refusals_ended != ended {
            // Let in, turned off, or signed out or in while the reply was
            // coming: it is about a refusal that is over.
            return;
        }
        match status {
            Some(Ok(status)) => {
                state.problem = Some(RelayProblem::KeptOut(status.refusal()));
            }
            Some(Err(ApiError::Refused(ApiRefusal::SignedOut, _))) => {
                drop(state);
                self.signed_out().await;
            }
            // Not asked, or not answered. What was said before stays, unless
            // it was about another refusal of the relay's.
            _ => {
                if matches!(state.problem, None | Some(RelayProblem::Relay(_))) {
                    state.problem = Some(RelayProblem::KeptOut(None));
                }
            }
        }
    }

    /// The relay let this device in, or is no longer used: whatever it
    /// refused before is over.
    pub async fn relay_let_in(&self) {
        let mut state = self.state.lock().await;
        state.refusals_ended += 1;
        state.problem.take_if(|problem| {
            matches!(problem, RelayProblem::Relay(_) | RelayProblem::KeptOut(_))
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::SystemTime;

    use super::*;
    use crate::api::test_api::{fake_api, run, Seen, TEST_PASS};

    /// A keychain item in memory, shared so a second runtime sees it. It
    /// counts writes and removals, and can be made unreadable (locked).
    #[derive(Clone, Default)]
    struct Memory {
        item: Arc<StdMutex<Option<Vec<u8>>>>,
        changes: Arc<StdMutex<usize>>,
        locked: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Memory {
        fn changes(&self) -> usize {
            *self.changes.lock().expect("changes")
        }
    }

    impl SecretVault for Memory {
        fn read(&self) -> Result<Option<Vec<u8>>, String> {
            if self.locked.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("the keychain is locked".into());
            }
            Ok(self.item.lock().expect("vault").clone())
        }
        fn write(&self, secret: &[u8]) -> Result<(), String> {
            *self.changes.lock().expect("changes") += 1;
            *self.item.lock().expect("vault") = Some(secret.to_vec());
            Ok(())
        }
        fn remove(&self) -> Result<(), String> {
            *self.changes.lock().expect("changes") += 1;
            *self.item.lock().expect("vault") = None;
            Ok(())
        }
    }

    fn device() -> ThisDevice {
        ThisDevice {
            key_hex: "a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f0".into(),
            name: "Mac".into(),
            platform: "macos",
        }
    }

    fn setup(api: &str) -> RelaySetup {
        RelaySetup {
            api: api.into(),
            web: Some("https://web.example.test".into()),
            client_id: crate::api::DESKTOP_CLIENT_ID,
        }
    }

    fn pass_reply(renew_after: &str) -> String {
        format!(
            r#"{{"data":{{"pass":"{TEST_PASS}","expiresAt":"2026-11-17T00:00:00.000Z","renewAfter":"{renew_after}","relayUrl":"https://relay.example.test/"}},"meta":{{}}}}"#
        )
    }

    const DEVICE_REPLY: &str =
        r#"{"data":{"deviceId":"d1","deviceKey":"k","name":"Mac","platform":"macos"},"meta":{}}"#;

    /// Unix seconds of 2026-11-15T00:00:00Z.
    const NOV_15: u64 = 1_794_700_800;

    /// A runtime already signed in (token `tok`), on or off.
    fn signed_in(api: &str, vault: &Memory, on: bool) -> RelayRuntime {
        let saved = Saved {
            token: Some("tok".into()),
            on,
            pass: None,
        };
        vault
            .write(&serde_json::to_vec(&saved).expect("json"))
            .expect("write");
        RelayRuntime::new(Some(setup(api)), Box::new(vault.clone())).polling_fast()
    }

    #[test]
    fn the_view_says_when_the_sign_in_code_ran_out_apart_from_its_words() {
        // The settings offer "Get a new code" on this, never by reading
        // the problem's wording.
        let relay = RelayRuntime::new(None, Box::new(Memory::default()));
        run(async {
            assert_eq!(relay.view().await.problem_kind, None);
            relay.set_problem(Some(RelayProblem::SignInExpired)).await;
            let view = relay.view().await;
            assert_eq!(view.problem_kind, Some(ProblemKind::SignInExpired));
            assert!(view.problem.is_some(), "the words still show");
            assert_eq!(
                serde_json::to_value(&view).expect("json")["problemKind"],
                "signInExpired",
                "as the settings read it"
            );
            relay.set_problem(Some(RelayProblem::SignInDenied)).await;
            assert_eq!(
                relay.view().await.problem_kind,
                Some(ProblemKind::SignInDenied)
            );
        });
    }

    #[test]
    fn the_desktop_has_a_relay_only_with_both_addresses_built_in() {
        assert_eq!(RelaySetup::desktop(None, None), None);
        assert_eq!(RelaySetup::desktop(Some("https://api.test"), None), None);
        assert_eq!(
            RelaySetup::desktop(Some(" "), Some("https://web.test")),
            None
        );
        let setup =
            RelaySetup::desktop(Some("https://api.test"), Some("https://web.test/")).expect("both");
        assert_eq!(
            setup.subscriptions_url().as_deref(),
            Some("https://web.test/subscriptions?module=kriyon_relay"),
            "the relay's own buy page, not every product"
        );
        assert_eq!(setup.client_id, "kriyon-desktop");
        run(async {
            let none = RelayRuntime::new(None, Box::new(Memory::default())).polling_fast();
            assert!(!none.view().await.available);
            assert!(none.start_sign_in().await.is_err());
        });
    }

    #[test]
    fn a_relay_api_that_isnt_https_is_not_used_unless_it_is_this_machine() {
        assert_eq!(RelaySetup::mobile(Some("http://api.example.test")), None);
        assert_eq!(
            RelaySetup::desktop(Some("https://api.test"), Some("http://web.example.test")),
            None,
            "the website too"
        );
        assert!(RelaySetup::mobile(Some("http://localhost:4001")).is_some());
        assert!(RelaySetup::mobile(Some("https://api.example.test")).is_some());
    }

    #[test]
    fn a_pass_naming_a_plain_http_relay_is_not_used() {
        let (base, _) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
            "POST /api/v1/kriyon-relay/passes" => (
                200,
                format!(
                    r#"{{"data":{{"pass":"{TEST_PASS}","expiresAt":"2026-11-17T00:00:00.000Z","renewAfter":"2026-11-15T00:00:00.000Z","relayUrl":"http://relay.example.test/"}},"meta":{{}}}}"#
                ),
            ),
            _ => (404, "{}".into()),
        });
        let relay = signed_in(&base, &Memory::default(), false);
        run(async {
            let _ = relay.set_on(true, &device()).await;
            assert_eq!(relay.access().await, None);
        });
    }

    #[test]
    fn the_sign_in_and_its_pass_never_print_their_secrets() {
        let saved = Saved {
            token: Some("secret-token".into()),
            on: true,
            pass: Some(crate::api::PassReply {
                pass: "secret-pass".into(),
                expires_at: "2026-11-17T00:00:00.000Z".into(),
                renew_after: "2026-11-15T00:00:00.000Z".into(),
                relay_url: "https://relay.example.test/".into(),
            }),
        };
        let printed = format!("{saved:?}");
        assert!(!printed.contains("secret-token"), "{printed}");
        assert!(!printed.contains("secret-pass"), "{printed}");
        assert!(
            printed.contains("relay.example.test"),
            "the rest still shows: {printed}"
        );
    }

    #[test]
    fn a_sign_in_is_waited_for_half_an_hour_at_most_whatever_the_api_says() {
        use std::time::Duration;
        assert_eq!(sign_in_valid_for(600), Duration::from_secs(600));
        assert_eq!(sign_in_valid_for(0), Duration::ZERO);
        // Years from now can't be added to the clock: the wait would panic.
        assert_eq!(
            sign_in_valid_for(u64::MAX),
            Duration::from_secs(SIGN_IN_AT_MOST_S)
        );
        assert!(std::time::Instant::now()
            .checked_add(sign_in_valid_for(u64::MAX))
            .is_some());
    }

    #[test]
    fn a_sign_in_never_polls_faster_than_every_five_seconds() {
        assert_eq!(poll_every_s(0, MIN_POLL_S), 5);
        assert_eq!(poll_every_s(1, MIN_POLL_S), 5);
        assert_eq!(poll_every_s(5, MIN_POLL_S), 5);
        assert_eq!(poll_every_s(9, MIN_POLL_S), 9);
        assert_eq!(
            poll_every_s(u64::MAX, MIN_POLL_S),
            POLL_AT_MOST_S,
            "an API that asks for years between polls is asked each minute"
        );
        let relay = RelayRuntime::new(None, Box::new(Memory::default()));
        assert_eq!(
            relay.min_poll_s, MIN_POLL_S,
            "an app's runtime keeps the floor"
        );
    }

    #[test]
    fn a_token_that_comes_after_the_sign_in_was_cancelled_is_not_kept() {
        use std::sync::mpsc;
        let (arrived, poll_came) = mpsc::channel::<()>();
        let (release, held) = mpsc::channel::<()>();
        let held = StdMutex::new(held);
        let (base, _) = fake_api(move |line, _| {
            match line {
            "POST /api/v1/admin/auth/device/code" => (
                200,
                r#"{"device_code":"dc","user_code":"X","verification_uri":"u","verification_uri_complete":"u","expires_in":600,"interval":0}"#.into(),
            ),
            "POST /api/v1/admin/auth/device/token" => {
                // The token is on its way when the person cancels.
                let _ = arrived.send(());
                let _ = held.lock().expect("held").recv();
                (200, r#"{"access_token":"tok","token_type":"Bearer"}"#.into())
            }
            _ => (404, "{}".into()),
        }
        });
        let vault = Memory::default();
        let relay = Arc::new(
            RelayRuntime::new(RelaySetup::mobile(Some(&base)), Box::new(vault.clone()))
                .polling_fast(),
        );
        run(async {
            let view = relay.start_sign_in().await.expect("started");
            let waiting = Arc::clone(&relay);
            let code = view.device_code().to_string();
            let waited =
                tokio::spawn(async move { waiting.wait_for_sign_in(&device(), &code).await });
            tokio::task::spawn_blocking(move || poll_came.recv())
                .await
                .expect("joins")
                .expect("the poll came");
            relay.cancel_sign_in().await;
            release.send(()).expect("released");
            assert!(!waited.await.expect("joins"), "not signed in");
            assert!(!relay.view().await.signed_in);
        });
        assert_eq!(vault.changes(), 0, "nothing written to the keychain");
    }

    #[test]
    fn a_pass_that_comes_after_signing_out_is_not_kept() {
        use std::sync::mpsc;
        let (arrived, pass_asked) = mpsc::channel::<()>();
        let (release, held) = mpsc::channel::<()>();
        let held = StdMutex::new(held);
        let (base, _) = fake_api(move |line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
            "POST /api/v1/kriyon-relay/passes" => {
                // The pass is on its way when the person signs out.
                let _ = arrived.send(());
                let _ = held.lock().expect("held").recv();
                (200, pass_reply("2026-11-15T00:00:00.000Z"))
            }
            _ => (404, "{}".into()),
        });
        let vault = Memory::default();
        let relay = Arc::new(signed_in(&base, &vault, false));
        run(async {
            let turning_on = Arc::clone(&relay);
            let turned_on =
                tokio::spawn(async move { turning_on.set_on(true, &device()).await.is_ok() });
            tokio::task::spawn_blocking(move || pass_asked.recv())
                .await
                .expect("joins")
                .expect("the pass was asked for");
            relay.sign_out().await.expect("signed out");
            release.send(()).expect("released");
            let _ = turned_on.await.expect("joins");
            assert!(!relay.view().await.signed_in);
            assert_eq!(relay.access().await, None, "no relay to use");
        });
        assert_eq!(
            vault.read().expect("reads"),
            None,
            "signed out: nothing of the account stays in the keychain"
        );
    }

    #[test]
    fn the_phone_has_a_relay_with_the_api_alone_and_no_place_to_buy() {
        assert_eq!(RelaySetup::mobile(None), None);
        assert_eq!(RelaySetup::mobile(Some("")), None);
        let setup = RelaySetup::mobile(Some("https://api.test/")).expect("the api");
        assert_eq!(setup.api, "https://api.test");
        assert_eq!(setup.client_id, "kriyon-mobile");
        assert_eq!(setup.subscriptions_url(), None);
        let relay = RelayRuntime::new(Some(setup), Box::new(Memory::default())).polling_fast();
        assert_eq!(relay.subscriptions_url(), None);
    }

    #[test]
    fn the_phone_signs_in_as_kriyon_mobile() {
        let (base, seen) = fake_api(|line, _| {
            match line {
            "POST /api/v1/admin/auth/device/code" => (
                200,
                r#"{"device_code":"dc","user_code":"X","verification_uri":"u","verification_uri_complete":"u","expires_in":600,"interval":0}"#.into(),
            ),
            _ => (404, "{}".into()),
        }
        });
        let relay = RelayRuntime::new(RelaySetup::mobile(Some(&base)), Box::new(Memory::default()))
            .polling_fast();
        run(async {
            relay.start_sign_in().await.expect("started");
        });
        let seen = seen.lock().expect("seen").clone();
        assert!(
            seen[0].body.contains(r#""client_id":"kriyon-mobile""#),
            "{:?}",
            seen[0]
        );
    }

    #[test]
    fn signing_in_keeps_the_token_and_fetches_a_pass_when_the_relay_is_on() {
        let polls = Arc::new(StdMutex::new(0));
        let counted = Arc::clone(&polls);
        let (base, seen) = fake_api(move |line, _| {
            match line {
            "POST /api/v1/admin/auth/device/code" => (
                200,
                r#"{"device_code":"dc","user_code":"ABCD1234","verification_uri":"https://web.example.test/device","verification_uri_complete":"https://web.example.test/device?code=ABCD1234","expires_in":600,"interval":0}"#.into(),
            ),
            "POST /api/v1/admin/auth/device/token" => {
                let mut n = counted.lock().expect("n");
                *n += 1;
                if *n < 3 {
                    (400, r#"{"error":"authorization_pending"}"#.into())
                } else {
                    (200, r#"{"access_token":"tok"}"#.into())
                }
            }
            "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
            "POST /api/v1/kriyon-relay/passes" => (200, pass_reply("2026-11-15T00:00:00.000Z")),
            _ => (404, "{}".into()),
        }
        });
        let vault = Memory::default();
        // The relay was turned on before, then the sign-in lapsed.
        vault
            .write(br#"{"token":null,"on":true,"pass":null}"#)
            .expect("write");
        let relay = RelayRuntime::new(Some(setup(&base)), Box::new(vault.clone())).polling_fast();
        run(async {
            let view = relay.start_sign_in().await.expect("started");
            assert_eq!(view.user_code, "ABCD1234");
            assert_eq!(
                relay.view().await.sign_in.expect("shown").user_code,
                "ABCD1234"
            );
            assert!(relay.wait_for_sign_in(&device(), view.device_code()).await);
            let view = relay.view().await;
            assert!(view.signed_in && view.on && view.sign_in.is_none());
            let (access, expires) = relay.access().await.expect("a pass");
            assert_eq!(access.pass, TEST_PASS);
            assert_eq!(access.url.to_string(), "https://relay.example.test/");
            assert_eq!(expires, 1_794_873_600);
        });
        // Kept: a new runtime on the same keychain item has it all.
        let again = RelayRuntime::new(Some(setup(&base)), Box::new(vault)).polling_fast();
        run(async {
            assert_eq!(again.access().await.expect("kept").0.pass, TEST_PASS);
        });
        let seen = seen.lock().expect("seen").clone();
        let register = seen
            .iter()
            .find(|s| s.line == "POST /api/v1/kriyon-relay/devices")
            .expect("registered");
        assert_eq!(register.authorization.as_deref(), Some("Bearer tok"));
    }

    /// A fake API whose sign-in is approved at once, and whose pass call
    /// answers `passes`.
    fn approving_api(passes: (u16, String)) -> String {
        let (base, _) = fake_api(move |line, _| {
            match line {
            "POST /api/v1/admin/auth/device/code" => (
                200,
                r#"{"device_code":"dc","user_code":"X","verification_uri":"u","verification_uri_complete":"u","expires_in":600,"interval":0}"#.into(),
            ),
            "POST /api/v1/admin/auth/device/token" => (200, r#"{"access_token":"tok"}"#.into()),
            "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
            "POST /api/v1/kriyon-relay/passes" => passes.clone(),
            _ => (404, "{}".into()),
        }
        });
        base
    }

    #[test]
    fn signing_in_turns_the_relay_on() {
        let base = approving_api((200, pass_reply("2026-11-15T00:00:00.000Z")));
        let relay =
            RelayRuntime::new(Some(setup(&base)), Box::new(Memory::default())).polling_fast();
        run(async {
            let view = relay.start_sign_in().await.expect("started");
            assert!(relay.wait_for_sign_in(&device(), view.device_code()).await);
            let view = relay.view().await;
            assert!(view.signed_in && view.on, "one step: signed in and on");
            assert!(relay.access().await.is_some(), "with a pass");
        });
    }

    #[test]
    fn signing_in_without_a_subscription_leaves_the_relay_off_and_says_why() {
        let base = approving_api((
            402,
            r#"{"error":{"code":"RELAY_NO_SUBSCRIPTION","message":"x","details":null}}"#.into(),
        ));
        let relay =
            RelayRuntime::new(Some(setup(&base)), Box::new(Memory::default())).polling_fast();
        run(async {
            let view = relay.start_sign_in().await.expect("started");
            assert!(relay.wait_for_sign_in(&device(), view.device_code()).await);
            let view = relay.view().await;
            assert!(view.signed_in && !view.on);
            assert_eq!(
                view.problem.as_deref(),
                Some("Our relay needs a subscription")
            );
        });
    }

    #[test]
    fn a_host_signs_a_paired_device_in_with_its_own_account() {
        // The API approves only a code that the same sign-in looked up first.
        let looked_up = StdMutex::new(false);
        let (base, seen) = fake_api(move |line, body| match (line, body) {
            ("GET /api/v1/admin/auth/device?user_code=GOODCODE", _) => {
                *looked_up.lock().expect("looked up") = true;
                (200, r#"{"user_code":"GOODCODE","status":"pending"}"#.into())
            }
            ("POST /api/v1/admin/auth/device/approve", body)
                if body.contains("GOODCODE") && *looked_up.lock().expect("looked up") =>
            {
                (200, r#"{"success":true}"#.into())
            }
            (
                "GET /api/v1/admin/auth/device?user_code=BADCODE1"
                | "POST /api/v1/admin/auth/device/approve",
                _,
            ) => (
                400,
                r#"{"error":"invalid_request","error_description":"Invalid user code"}"#.into(),
            ),
            _ => (404, "{}".into()),
        });
        run(async {
            let signed_out =
                RelayRuntime::new(Some(setup(&base)), Box::new(Memory::default())).polling_fast();
            assert_eq!(
                signed_out.approve_for_device("GOODCODE").await,
                SharedSignInEnd::HostSignedOut
            );
            let relay = signed_in(&base, &Memory::default(), true);
            assert_eq!(
                relay.approve_for_device("GOODCODE").await,
                SharedSignInEnd::Approved
            );
            assert_eq!(
                relay.approve_for_device("BADCODE1").await,
                SharedSignInEnd::Failed
            );
            assert_eq!(
                relay.approve_for_device("no good").await,
                SharedSignInEnd::Failed,
                "never sent"
            );
        });
        let seen = seen.lock().expect("seen").clone();
        assert_eq!(
            seen.iter().map(|s| s.line.as_str()).collect::<Vec<_>>(),
            [
                "GET /api/v1/admin/auth/device?user_code=GOODCODE",
                "POST /api/v1/admin/auth/device/approve",
                "GET /api/v1/admin/auth/device?user_code=BADCODE1",
            ],
            "the bad-looking code never left, the unknown one wasn't approved"
        );
        assert!(seen
            .iter()
            .all(|s| s.authorization.as_deref() == Some("Bearer tok")));
        assert!(seen[1].body.contains(r#""userCode":"GOODCODE""#));
    }

    #[test]
    fn a_host_whose_sign_in_lapsed_says_so_when_asked_to_sign_a_device_in() {
        let (base, _) = fake_api(|_, _| (401, "{}".into()));
        run(async {
            let relay = signed_in(&base, &Memory::default(), true);
            assert_eq!(
                relay.approve_for_device("GOODCODE").await,
                SharedSignInEnd::HostSignedOut
            );
            assert!(!relay.view().await.signed_in, "the dead token is forgotten");
        });
    }

    #[test]
    fn a_refused_sign_in_says_so() {
        let (base, _) = fake_api(|line, _| {
            match line {
            "POST /api/v1/admin/auth/device/code" => (
                200,
                r#"{"device_code":"dc","user_code":"X","verification_uri":"u","verification_uri_complete":"u","expires_in":600,"interval":0}"#.into(),
            ),
            _ => (400, r#"{"error":"access_denied"}"#.into()),
        }
        });
        let relay =
            RelayRuntime::new(Some(setup(&base)), Box::new(Memory::default())).polling_fast();
        run(async {
            let view = relay.start_sign_in().await.expect("started");
            assert!(!relay.wait_for_sign_in(&device(), view.device_code()).await);
            let view = relay.view().await;
            assert!(!view.signed_in);
            assert_eq!(
                view.problem.as_deref(),
                Some(RelayProblem::SignInDenied.message().as_str())
            );
        });
    }

    #[test]
    fn turning_the_relay_on_needs_a_sign_in_and_a_subscription() {
        let (base, _) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
            "POST /api/v1/kriyon-relay/passes" => (
                402,
                r#"{"error":{"code":"RELAY_NO_SUBSCRIPTION","message":"x","details":null}}"#.into(),
            ),
            _ => (404, "{}".into()),
        });
        run(async {
            let signed_out =
                RelayRuntime::new(Some(setup(&base)), Box::new(Memory::default())).polling_fast();
            assert_eq!(
                signed_out.set_on(true, &device()).await,
                Err("Sign in first".to_string())
            );
            let relay = signed_in(&base, &Memory::default(), false);
            assert_eq!(
                relay.set_on(true, &device()).await,
                Err("Our relay needs a subscription".to_string())
            );
            assert!(!relay.view().await.on, "stays off");
            assert_eq!(relay.set_on(false, &device()).await, Ok(None));
        });
    }

    #[test]
    fn a_plan_with_every_device_used_says_so_in_the_apis_words() {
        const PACKAGE: &str = "You've used all 25 devices in your package. Remove one to add another. Need more than 25 devices per person? Contact us.";
        let (base, _) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (
                409,
                format!(
                    r#"{{"error":{{"code":"RELAY_DEVICE_LIMIT","message":"{PACKAGE}","details":null}}}}"#
                ),
            ),
            _ => (404, "{}".into()),
        });
        let relay = signed_in(&base, &Memory::default(), false);
        run(async {
            assert_eq!(
                relay.set_on(true, &device()).await,
                Err(PACKAGE.to_string())
            );
            let view = relay.view().await;
            assert!(!view.on, "stays off");
            assert_eq!(view.problem.as_deref(), Some(PACKAGE));
            assert_eq!(view.problem_kind, Some(ProblemKind::Api));
        });
    }

    #[test]
    fn the_daily_limit_on_new_devices_is_said_once_and_not_asked_again() {
        const DAILY: &str = "You've added 30 devices today. Try again tomorrow.";
        let (base, seen) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (
                429,
                format!(
                    r#"{{"error":{{"code":"RATE_LIMITED","message":"{DAILY}","details":null}}}}"#
                ),
            ),
            _ => (404, "{}".into()),
        });
        let relay = signed_in(&base, &Memory::default(), false);
        run(async {
            assert_eq!(relay.set_on(true, &device()).await, Err(DAILY.to_string()));
            assert_eq!(relay.view().await.problem.as_deref(), Some(DAILY));
            assert!(relay.view().await.signed_in, "still signed in");
        });
        assert_eq!(seen.lock().expect("seen").len(), 1, "asked once, no loop");
        // Without the API's words (something in front of it answered), ours.
        let (wordless, _) = fake_api(|_, _| (429, String::new()));
        let relay = signed_in(&wordless, &Memory::default(), false);
        run(async {
            assert_eq!(
                relay.set_on(true, &device()).await,
                Err("Too many tries. Try again later".to_string())
            );
        });
    }

    /// A status reply with `used` of `limit` devices.
    fn status_reply(used: usize, limit: &str, daily: bool) -> String {
        let devices = vec![DEVICE_REPLY_BODY; used].join(",");
        format!(
            r#"{{"data":{{"subscription":null,"devices":[{devices}],"deviceLimit":{limit},"newDeviceLimitReached":{daily},"blocked":false}},"meta":{{}}}}"#
        )
    }

    const DEVICE_REPLY_BODY: &str =
        r#"{"deviceId":"d1","deviceKey":"k","name":"Mac","platform":"macos"}"#;

    /// A signed-in relay whose turning on was refused with `code` (HTTP
    /// `http`), and whose status answers `status`.
    fn limited(http: u16, code: &str, status: String) -> RelayRuntime {
        let refusal =
            format!(r#"{{"error":{{"code":"{code}","message":"Limit words","details":null}}}}"#);
        let (base, _) = fake_api(move |line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (http, refusal.clone()),
            "GET /api/v1/kriyon-relay/status" => (200, status.clone()),
            _ => (404, "{}".into()),
        });
        let relay = signed_in(&base, &Memory::default(), false);
        run(async {
            assert!(relay.set_on(true, &device()).await.is_err());
            assert!(relay.view().await.problem.is_some(), "said");
        });
        relay
    }

    #[test]
    fn a_limit_is_no_longer_said_once_the_status_shows_room() {
        for (http, code, status, stays) in [
            (409, "RELAY_DEVICE_LIMIT", status_reply(2, "2", false), true),
            (
                409,
                "RELAY_DEVICE_LIMIT",
                status_reply(1, "2", false),
                false,
            ),
            (
                409,
                "RELAY_DEVICE_LIMIT",
                status_reply(2, "null", false),
                false,
            ),
            // Just refused: the hour's limit isn't over.
            (429, "RATE_LIMITED", status_reply(1, "2", false), true),
        ] {
            let relay = limited(http, code, status.clone());
            run(async {
                relay.account().await.expect("status");
                assert_eq!(
                    relay.view().await.problem.is_some(),
                    stays,
                    "{code}: {status}"
                );
            });
        }
    }

    #[test]
    fn a_slow_down_ends_by_the_limit_of_the_call_it_was_for() {
        let (minute, hour) = (PASS_LIMIT, HOURLY_LIMIT);
        let just_under = |limit: Duration| limit.checked_sub(Duration::from_secs(1)).expect("s");
        for (call, after, daily, over) in [
            // Answered now, so it is over, whatever other limit stands.
            (ApiCall::Status, Duration::ZERO, false, true),
            (ApiCall::Status, Duration::ZERO, true, true),
            // Passes have a limit by the minute.
            (ApiCall::Pass, just_under(minute), false, false),
            (ApiCall::Pass, minute, false, true),
            (ApiCall::Pass, minute, true, true),
            // Adding is limited by the hour and by the day.
            (ApiCall::AddDevice, just_under(hour), false, false),
            (ApiCall::AddDevice, hour, false, true),
            (ApiCall::AddDevice, hour, true, false),
            // Removing, by the hour only.
            (ApiCall::RemoveDevice, just_under(hour), false, false),
            (ApiCall::RemoveDevice, hour, true, true),
        ] {
            let problem = RelayProblem::SlowDown {
                call,
                at: SystemTime::UNIX_EPOCH,
                words: None,
            };
            let status = status_of(&status_reply(1, "2", daily));
            assert_eq!(
                problem.settled_by(&status, SystemTime::UNIX_EPOCH + after),
                over,
                "{call:?} after {after:?}, the day's limit reached: {daily}"
            );
        }
    }

    /// The status a `status_reply` body holds.
    fn status_of(body: &str) -> RelayStatus {
        let reply: serde_json::Value = serde_json::from_str(body).expect("json");
        serde_json::from_value(reply["data"].clone()).expect("status")
    }

    /// The call the "slow down" now shown was for.
    async fn slowed(relay: &RelayRuntime) -> Option<ApiCall> {
        match relay.state.lock().await.problem {
            Some(RelayProblem::SlowDown { call, .. }) => Some(call),
            _ => None,
        }
    }

    #[test]
    fn a_slow_down_is_kept_with_the_call_it_was_for() {
        for (refused, call) in [
            ("POST /api/v1/kriyon-relay/devices", ApiCall::AddDevice),
            ("POST /api/v1/kriyon-relay/passes", ApiCall::Pass),
            (
                "DELETE /api/v1/kriyon-relay/devices/d1",
                ApiCall::RemoveDevice,
            ),
            ("GET /api/v1/kriyon-relay/status", ApiCall::Status),
        ] {
            let (base, _) = fake_api(move |line, _| match line {
                line if line == refused => (429, String::new()),
                "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
                _ => (404, "{}".into()),
            });
            let relay = signed_in(&base, &Memory::default(), false);
            run(async {
                let failed = match call {
                    ApiCall::AddDevice | ApiCall::Pass => {
                        relay.set_on(true, &device()).await.is_err()
                    }
                    ApiCall::RemoveDevice => relay.remove_device("d1").await.is_err(),
                    ApiCall::Status => relay.account().await.is_err(),
                };
                assert!(failed, "{refused}");
                assert_eq!(slowed(&relay).await, Some(call), "{refused}");
            });
        }
    }

    #[test]
    fn a_removal_that_works_ends_the_slow_down_of_an_earlier_one() {
        let replies = StdMutex::new(vec![
            (200, r#"{"data":null,"meta":{}}"#.to_string()),
            (429, String::new()),
        ]);
        let (base, _) = fake_api(move |line, _| match line {
            "DELETE /api/v1/kriyon-relay/devices/d1" => {
                replies.lock().expect("replies").pop().expect("one more")
            }
            _ => (404, "{}".into()),
        });
        let relay = signed_in(&base, &Memory::default(), false);
        run(async {
            assert!(relay.remove_device("d1").await.is_err());
            assert_eq!(slowed(&relay).await, Some(ApiCall::RemoveDevice));
            relay.remove_device("d1").await.expect("removed");
            assert_eq!(relay.view().await.problem, None);
        });
    }

    #[test]
    fn a_device_that_is_added_ends_the_slow_down_of_an_earlier_try() {
        let replies = StdMutex::new(vec![(200, DEVICE_REPLY.to_string()), (429, String::new())]);
        let (base, _) = fake_api(move |line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => {
                replies.lock().expect("replies").pop().expect("one more")
            }
            // The service is down for the pass: nothing new to say.
            _ => (503, String::new()),
        });
        let relay = signed_in(&base, &Memory::default(), false);
        run(async {
            assert!(relay.set_on(true, &device()).await.is_err());
            assert_eq!(slowed(&relay).await, Some(ApiCall::AddDevice));
            assert!(relay.set_on(true, &device()).await.is_err());
            assert_eq!(slowed(&relay).await, None);
        });
    }

    #[test]
    fn a_removal_that_works_leaves_another_calls_slow_down() {
        let (base, _) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (429, String::new()),
            "DELETE /api/v1/kriyon-relay/devices/d1" => (200, r#"{"data":null,"meta":{}}"#.into()),
            _ => (404, "{}".into()),
        });
        let relay = signed_in(&base, &Memory::default(), false);
        run(async {
            assert!(relay.set_on(true, &device()).await.is_err());
            relay.remove_device("d1").await.expect("removed");
            assert_eq!(slowed(&relay).await, Some(ApiCall::AddDevice));
        });
    }

    #[test]
    fn another_problem_stays_when_the_status_is_read() {
        let relay = limited(402, "RELAY_NO_SUBSCRIPTION", status_reply(0, "2", false));
        run(async {
            relay.account().await.expect("status");
            assert!(relay.view().await.problem.is_some());
        });
    }

    /// A signed-in relay, its API refusing a removal with the hour's limit
    /// and answering each status read with the next of `statuses`.
    fn removal_refused(statuses: Vec<(u16, String)>) -> RelayRuntime {
        let next = StdMutex::new(statuses.into_iter());
        let (base, _) = fake_api(move |line, _| match line {
            "DELETE /api/v1/kriyon-relay/devices/d1" => (429, String::new()),
            "GET /api/v1/kriyon-relay/status" => {
                next.lock().expect("next").next().expect("one more status")
            }
            _ => (404, "{}".into()),
        });
        signed_in(&base, &Memory::default(), false)
    }

    #[test]
    fn a_refused_status_read_is_over_once_a_status_read_answers() {
        let relay = removal_refused(vec![
            (429, String::new()),
            (200, status_reply(1, "2", true)),
        ]);
        run(async {
            assert!(relay.account().await.is_err());
            let view = relay.view().await;
            assert!(view.problem.is_some(), "said");
            assert_eq!(
                serde_json::to_value(&view).expect("json")["accountRead"],
                "slowDown",
                "so the settings stop asking"
            );
            relay.account().await.expect("status");
            let view = relay.view().await;
            assert_eq!(view.problem, None);
            assert_eq!(view.account_read, AccountRead::Open);
        });
    }

    #[test]
    fn a_refused_removal_stays_said_but_isnt_a_refused_status_read() {
        let relay = removal_refused(vec![
            (200, status_reply(1, "2", false)),
            (429, String::new()),
            (200, status_reply(1, "2", false)),
        ]);
        run(async {
            assert!(relay.remove_device("d1").await.is_err());
            relay.account().await.expect("status");
            let view = relay.view().await;
            assert!(view.problem.is_some(), "the hour isn't over");
            assert_eq!(view.account_read, AccountRead::Open, "may be read again");
            // A status read refused in between doesn't end the removal's hour.
            assert!(relay.account().await.is_err());
            relay.account().await.expect("status");
            assert!(relay.view().await.problem.is_some(), "still not over");
        });
    }

    #[test]
    fn a_pass_is_renewed_once_due_and_kept_when_the_api_is_down() {
        let (base, seen) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
            "POST /api/v1/kriyon-relay/passes" => (200, pass_reply("2026-11-15T00:00:00.000Z")),
            _ => (404, "{}".into()),
        });
        let relay = signed_in(&base, &Memory::default(), false);
        run(async {
            relay.set_on(true, &device()).await.expect("on");
            let calls = seen.lock().expect("seen").len();
            assert!(!relay.renew(NOV_15 - 1, &device(), false).await, "not due");
            assert_eq!(seen.lock().expect("seen").len(), calls);
            assert!(relay.renew(NOV_15, &device(), false).await, "due");
            assert!(relay.renew(NOV_15 - 1, &device(), true).await, "forced");
        });
        // The API goes away: the pass in hand stays.
        let gone = signed_in("http://127.0.0.1:1", &Memory::default(), true);
        run(async {
            assert!(!gone.renew(NOV_15, &device(), false).await);
            assert!(
                gone.view().await.problem.is_none(),
                "not the person's problem"
            );
        });
    }

    #[test]
    fn an_unknown_device_is_registered_and_asked_again() {
        let passes = Arc::new(StdMutex::new(0));
        let counted = Arc::clone(&passes);
        let (base, seen) = fake_api(move |line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
            "POST /api/v1/kriyon-relay/passes" => {
                let mut n = counted.lock().expect("n");
                *n += 1;
                if *n == 1 {
                    (
                        404,
                        r#"{"error":{"code":"RELAY_DEVICE_UNKNOWN","message":"x","details":null}}"#
                            .into(),
                    )
                } else {
                    (200, pass_reply("2026-11-15T00:00:00.000Z"))
                }
            }
            _ => (404, "{}".into()),
        });
        let vault = Memory::default();
        vault
            .write(
                &serde_json::to_vec(&Saved {
                    token: Some("tok".into()),
                    on: true,
                    pass: None,
                })
                .expect("json"),
            )
            .expect("write");
        let relay = RelayRuntime::new(Some(setup(&base)), Box::new(vault)).polling_fast();
        run(async {
            assert!(relay.renew(NOV_15, &device(), false).await);
        });
        let lines: Vec<String> = seen
            .lock()
            .expect("seen")
            .iter()
            .map(|s| s.line.clone())
            .collect();
        assert_eq!(
            lines,
            [
                "POST /api/v1/kriyon-relay/passes",
                "POST /api/v1/kriyon-relay/devices",
                "POST /api/v1/kriyon-relay/passes"
            ]
        );
    }

    #[test]
    fn a_signed_out_renewal_asks_to_sign_in_and_keeps_the_pass() {
        let (base, _) = fake_api(|line, _| match line {
            "POST /api/v1/kriyon-relay/devices" => (200, DEVICE_REPLY.into()),
            "POST /api/v1/kriyon-relay/passes" => (401, "{}".into()),
            _ => (404, "{}".into()),
        });
        let vault = Memory::default();
        let saved = Saved {
            token: Some("tok".into()),
            on: true,
            pass: Some(PassReply {
                pass: TEST_PASS.into(),
                expires_at: "2026-11-17T00:00:00.000Z".into(),
                renew_after: "2026-11-15T00:00:00.000Z".into(),
                relay_url: "https://relay.example.test/".into(),
            }),
        };
        vault
            .write(&serde_json::to_vec(&saved).expect("json"))
            .expect("write");
        let relay = RelayRuntime::new(Some(setup(&base)), Box::new(vault)).polling_fast();
        run(async {
            assert!(!relay.renew(NOV_15, &device(), false).await);
            let view = relay.view().await;
            assert!(!view.signed_in);
            assert_eq!(view.problem.as_deref(), Some("Sign in again"));
            assert!(relay.access().await.is_some(), "the pass still works");
        });
    }

    #[test]
    fn the_relays_refusals_are_remembered_and_say_whether_to_renew() {
        let relay = signed_in("http://127.0.0.1:1", &Memory::default(), true);
        run(async {
            assert!(relay.relay_refused(RelayAction::Renew).await);
            assert!(!relay.relay_refused(RelayAction::Removed).await);
            assert_eq!(
                relay.view().await.problem.as_deref(),
                Some("This device was removed from your relay account")
            );
            assert!(!relay.relay_refused(RelayAction::Report).await);
            // The relay's own ceiling, or this device's links: no package's
            // number in it.
            assert!(!relay.relay_refused(RelayAction::RetryLater).await);
            let later = relay.view().await.problem.expect("said");
            assert!(!later.contains("10"), "{later}");
            assert!(later.contains("tries again later"), "{later}");
        });
    }

    /// A relay whose status answers each of `replies` in turn, the last one
    /// again and again; and how often it was asked.
    fn with_status(replies: Vec<(u16, String)>) -> (RelayRuntime, Arc<StdMutex<Vec<Seen>>>) {
        let next = StdMutex::new(replies.into_iter().peekable());
        let (base, seen) = fake_api(move |_, _| {
            let mut next = next.lock().expect("replies");
            let reply = next.next().expect("a reply");
            if next.peek().is_none() {
                *next = vec![reply.clone()].into_iter().peekable();
            }
            reply
        });
        (signed_in(&base, &Memory::default(), true), seen)
    }

    fn account_reply(subscription: &str, blocked: bool) -> (u16, String) {
        let subscription = match subscription {
            "" => "null".to_string(),
            state => format!(r#"{{"state":"{state}","plan":"monthly","paidUntil":null}}"#),
        };
        let reply = format!(
            r#"{{"data":{{"subscription":{subscription},"devices":[],"deviceLimit":10,"blocked":{blocked}}},"meta":{{}}}}"#
        );
        (200, reply)
    }

    const NOT_YET: &str = "Our relay hasn't let this device in yet. Kriyon keeps trying";

    #[test]
    fn a_refused_account_is_told_what_its_status_says() {
        for (state, blocked, words) in [
            ("active", true, "Relay access is suspended for this account"),
            ("", false, "Our relay needs a subscription"),
            ("pending", false, "Our relay needs a subscription"),
            ("past_due", false, "Our relay needs a subscription"),
            ("expired", false, "Our relay needs a subscription"),
            ("active", false, NOT_YET),
            ("canceled", false, NOT_YET),
        ] {
            let (relay, _) = with_status(vec![account_reply(state, blocked)]);
            run(async {
                assert!(!relay.relay_refused(RelayAction::CheckStatus).await);
                let view = relay.view().await;
                assert_eq!(view.problem.as_deref(), Some(words), "{state} {blocked}");
                assert_eq!(view.problem_kind, Some(ProblemKind::Relay));
            });
        }
    }

    #[test]
    fn a_refusal_that_repeats_asks_for_the_status_once() {
        let (relay, seen) = with_status(vec![account_reply("", false)]);
        run(async {
            for _ in 0..5 {
                relay.relay_refused(RelayAction::CheckStatus).await;
            }
            assert_eq!(
                relay.view().await.problem.as_deref(),
                Some("Our relay needs a subscription"),
                "still said"
            );
        });
        assert_eq!(seen.lock().expect("seen").len(), 1);
    }

    #[test]
    fn a_status_that_cant_be_read_never_calls_the_account_suspended() {
        for (reply, words) in [
            ((503, "{}".to_string()), NOT_YET),
            ((429, "{}".to_string()), NOT_YET),
            ((401, "{}".to_string()), "Sign in again"),
        ] {
            let (relay, _) = with_status(vec![reply]);
            run(async {
                relay.relay_refused(RelayAction::CheckStatus).await;
                assert_eq!(relay.view().await.problem.as_deref(), Some(words));
            });
        }
    }

    /// A refusal whose status reply (`reply`) arrives only after `meanwhile`.
    async fn answered_late(
        reply: (u16, String),
        meanwhile: impl AsyncFnOnce(&RelayRuntime),
    ) -> RelayRuntime {
        let (release, released) = std::sync::mpsc::channel::<()>();
        let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let arrived = Arc::clone(&asked);
        let (base, _) = fake_api(move |_, _| {
            arrived.store(true, std::sync::atomic::Ordering::Relaxed);
            released
                .recv_timeout(Duration::from_secs(10))
                .expect("released");
            reply.clone()
        });
        let relay = signed_in(&base, &Memory::default(), true);
        tokio::join!(relay.relay_refused(RelayAction::CheckStatus), async {
            while !asked.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            meanwhile(&relay).await;
            release.send(()).expect("release");
        });
        relay
    }

    #[test]
    fn a_status_that_comes_late_brings_no_message_back() {
        run(async {
            for (case, reply) in [
                ("no subscription", account_reply("", false)),
                ("signed out", (401, "{}".into())),
                ("down", (503, "{}".into())),
            ] {
                let relay = answered_late(reply.clone(), async |relay| {
                    relay.set_on(false, &device()).await.expect("off");
                })
                .await;
                assert_eq!(relay.problem().await, None, "off, {case}");

                let relay = answered_late(reply.clone(), async |relay| {
                    relay.sign_out().await.expect("signed out");
                })
                .await;
                assert_eq!(relay.problem().await, None, "signed out, {case}");
            }
            // A new endpoint was let in while the old one's reply was coming.
            let relay = answered_late(account_reply("", false), async |relay| {
                relay.relay_let_in().await;
            })
            .await;
            assert_eq!(relay.problem().await, None, "let in");
        });
    }

    #[test]
    fn a_refusal_once_the_relay_is_off_or_signed_out_is_not_said() {
        // The endpoint closes a moment after: its relay may still refuse it
        // meanwhile.
        for signed_out in [false, true] {
            let (relay, seen) = with_status(vec![account_reply("", false)]);
            run(async {
                if signed_out {
                    relay.sign_out().await.expect("signed out");
                } else {
                    relay.set_on(false, &device()).await.expect("off");
                }
                for action in [
                    RelayAction::CheckStatus,
                    RelayAction::Renew,
                    RelayAction::Removed,
                    RelayAction::RetryLater,
                    RelayAction::Report,
                ] {
                    assert!(!relay.relay_refused(action).await, "{action:?}");
                    assert_eq!(relay.problem().await, None, "{action:?} {signed_out}");
                }
            });
            assert!(seen.lock().expect("seen").is_empty(), "nothing asked");
        }
    }

    #[test]
    fn the_settings_failed_read_leaves_what_the_relay_said() {
        let down = (503, "{}".to_string());
        let (relay, _) = with_status(vec![account_reply("active", false), down]);
        run(async {
            relay.relay_refused(RelayAction::CheckStatus).await;
            assert!(relay.account().await.is_err(), "the settings show this");
            assert_eq!(relay.view().await.problem.as_deref(), Some(NOT_YET));
            relay.relay_let_in().await;
            assert!(relay.account().await.is_err());
            assert_eq!(relay.problem().await, None, "nothing that would stick");
        });
    }

    #[test]
    fn the_settings_own_read_brings_the_reason_up_to_date() {
        let (relay, _) = with_status(vec![
            account_reply("expired", false),
            account_reply("active", false),
            account_reply("active", true),
        ]);
        run(async {
            relay.relay_refused(RelayAction::CheckStatus).await;
            for words in [NOT_YET, "Relay access is suspended for this account"] {
                relay.account().await.expect("status");
                assert_eq!(relay.view().await.problem.as_deref(), Some(words));
            }
        });
    }

    #[test]
    fn being_let_in_ends_only_what_the_relay_refused() {
        let (relay, _) = with_status(vec![account_reply("active", true)]);
        run(async {
            for action in [RelayAction::CheckStatus, RelayAction::RetryLater] {
                relay.relay_refused(action).await;
                relay.relay_let_in().await;
                assert_eq!(relay.problem().await, None, "{action:?}");
            }
            // The pass in hand still works; the next one won't come.
            let lapsed = RelayProblem::Api(ApiRefusal::NoSubscription, None);
            relay.set_problem(Some(lapsed.clone())).await;
            relay.relay_let_in().await;
            assert_eq!(relay.problem().await, Some(lapsed));
            // Turned off, the relay keeps nobody out.
            relay.set_problem(Some(RelayProblem::KeptOut(None))).await;
            relay.set_on(false, &device()).await.expect("off");
            assert_eq!(relay.problem().await, None);
        });
    }

    #[test]
    fn signing_out_forgets_everything() {
        let vault = Memory::default();
        let relay = signed_in("http://127.0.0.1:1", &vault, true);
        run(async {
            relay.sign_out().await.expect("out");
            let view = relay.view().await;
            assert!(!view.signed_in && !view.on);
        });
        assert_eq!(vault.read().expect("read"), None);
    }

    #[test]
    fn a_locked_keychain_never_loses_the_sign_in() {
        let vault = Memory::default();
        let relay = signed_in("http://127.0.0.1:1", &vault, true);
        vault
            .locked
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let before = vault.changes();
        run(async {
            assert!(!relay.view().await.signed_in, "unread: looks signed out");
            assert!(relay.access().await.is_none());
            assert!(!relay.renew(NOV_15, &device(), false).await);
        });
        assert_eq!(vault.changes(), before, "nothing written or removed");
        vault
            .locked
            .store(false, std::sync::atomic::Ordering::Relaxed);
        run(async {
            assert!(relay.view().await.signed_in, "read again once unlocked");
        });
    }

    #[test]
    fn reading_the_relay_writes_nothing() {
        let vault = Memory::default();
        let relay = signed_in("http://127.0.0.1:1", &vault, true);
        let before = vault.changes();
        run(async {
            relay.view().await;
            relay.access().await;
            relay.renew(NOV_15 - 1, &device(), false).await;
        });
        assert_eq!(vault.changes(), before);
    }

    #[test]
    fn signed_out_the_relays_refusal_asks_to_sign_in_again() {
        // The API ended the sign-in: the relay is still on, with the pass in
        // hand.
        let vault = Memory::default();
        vault
            .write(br#"{"token":null,"on":true,"pass":null}"#)
            .expect("write");
        let relay = RelayRuntime::new(Some(setup("http://127.0.0.1:1")), Box::new(vault));
        run(async {
            assert!(
                !relay.relay_refused(RelayAction::Renew).await,
                "no token to renew with"
            );
            assert_eq!(relay.view().await.problem.as_deref(), Some("Sign in again"));
        });
    }

    #[test]
    fn a_waiter_only_follows_its_own_sign_in() {
        let (base, _) = fake_api(|line, _| {
            match line {
            "POST /api/v1/admin/auth/device/code" => (
                200,
                r#"{"device_code":"dc","user_code":"X","verification_uri":"u","verification_uri_complete":"u","expires_in":600,"interval":0}"#.into(),
            ),
            _ => (200, r#"{"access_token":"tok"}"#.into()),
        }
        });
        let relay =
            RelayRuntime::new(Some(setup(&base)), Box::new(Memory::default())).polling_fast();
        run(async {
            relay.start_sign_in().await.expect("started");
            assert!(!relay.wait_for_sign_in(&device(), "an-older-code").await);
            assert!(!relay.view().await.signed_in);
        });
    }

    #[test]
    fn the_current_sign_in_can_be_waited_for_without_its_code() {
        let (base, _) = fake_api(|line, _| {
            match line {
            "POST /api/v1/admin/auth/device/code" => (
                200,
                r#"{"device_code":"dc","user_code":"X","verification_uri":"u","verification_uri_complete":"u","expires_in":600,"interval":0}"#.into(),
            ),
            _ => (200, r#"{"access_token":"tok"}"#.into()),
        }
        });
        let relay =
            RelayRuntime::new(Some(setup(&base)), Box::new(Memory::default())).polling_fast();
        run(async {
            assert!(
                !relay.wait_for_current_sign_in(&device()).await,
                "none started"
            );
            relay.start_sign_in().await.expect("started");
            assert!(relay.wait_for_current_sign_in(&device()).await);
            assert!(relay.view().await.signed_in);
        });
    }
}
