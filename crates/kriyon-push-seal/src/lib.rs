//! Push without stored tokens (spec §10): the phone seals its push token to
//! the push sender's key, once per host; the host signs each wake-up it asks
//! the sender for; the sender checks the signature, opens the token in
//! memory, sends one alert and forgets it.
//!
//! Its own crate, so the push sender builds it without the rest of the
//! protocol (and its zstd).
//!
//! The wire shapes here are pinned by `tests/push_vectors.json`, made by an
//! independent Python implementation the phone library also checks against.

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem as _, OpModeR, OpModeS, Serializable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// HPKE `info` for sealing a push token.
pub const TOKEN_INFO: &[u8] = b"kriyon push token v1";

/// The first field of a signed wake-up, so the signature means nothing else.
pub const WAKE_CONTEXT: &str = "kriyon push wake v1";

/// The most sealed bytes a wake-up may carry: a push token is at most a few
/// hundred bytes, and HPKE adds 48.
pub const MAX_SEALED: usize = 1024;

/// The X25519 encapsulated key at the front of a sealed token.
const ENC_LEN: usize = 32;

/// Which push service delivers to the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    /// Apple's push service (iPhone).
    Apns,
    /// Firebase Cloud Messaging (Android).
    Fcm,
}

/// What the phone seals: its push token, for one host, until `expires`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTokenPlain {
    pub token: String,
    pub platform: Platform,
    /// The host this copy is for: the sender sends only when this host signs.
    pub host_id: [u8; 32],
    /// Unix seconds; about 60 days on, renewed on every connect.
    pub expires: u64,
}

impl PushTokenPlain {
    /// Its postcard bytes: what is sealed.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        // Plain data with no maps or floats: postcard can't fail on it.
        postcard::to_allocvec(self).unwrap_or_default()
    }
}

/// Why a sealed token couldn't be sealed or opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushError {
    /// Not a key the sender could have published.
    BadKey,
    /// Too short, too long, tampered, or sealed to another key.
    Unopenable,
    /// Opened, but not a token.
    Malformed,
}

/// The public key of the sender's `secret`, as it publishes it.
#[must_use]
pub fn push_public_key(secret: &[u8; 32]) -> [u8; 32] {
    let Ok(secret) = <X25519HkdfSha256 as hpke::Kem>::PrivateKey::from_bytes(secret) else {
        // Any 32 bytes are an X25519 secret.
        return [0; 32];
    };
    X25519HkdfSha256::sk_to_pk(&secret).to_bytes().into()
}

/// Seal `plain` to the sender's `public` key (HPKE base mode): the
/// encapsulated key, then the ciphertext.
///
/// # Errors
/// [`PushError::BadKey`] for a key that isn't a usable X25519 key.
pub fn seal_push_token(public: &[u8; 32], plain: &PushTokenPlain) -> Result<Vec<u8>, PushError> {
    let public = <X25519HkdfSha256 as hpke::Kem>::PublicKey::from_bytes(public)
        .map_err(|_| PushError::BadKey)?;
    let (enc, ciphertext) =
        hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
            &OpModeS::Base,
            &public,
            TOKEN_INFO,
            &plain.to_bytes(),
            b"",
        )
        .map_err(|_| PushError::BadKey)?;
    let mut sealed = enc.to_bytes().to_vec();
    sealed.extend_from_slice(&ciphertext);
    Ok(sealed)
}

/// Open a sealed token with the sender's `secret`, in memory.
///
/// # Errors
/// [`PushError::Unopenable`] or [`PushError::Malformed`].
pub fn open_push_token(secret: &[u8; 32], sealed: &[u8]) -> Result<PushTokenPlain, PushError> {
    if sealed.len() <= ENC_LEN || sealed.len() > MAX_SEALED {
        return Err(PushError::Unopenable);
    }
    let (enc, ciphertext) = sealed.split_at(ENC_LEN);
    let secret = <X25519HkdfSha256 as hpke::Kem>::PrivateKey::from_bytes(secret)
        .map_err(|_| PushError::BadKey)?;
    let enc = <X25519HkdfSha256 as hpke::Kem>::EncappedKey::from_bytes(enc)
        .map_err(|_| PushError::Unopenable)?;
    let plain = hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
        &OpModeR::Base,
        &secret,
        &enc,
        TOKEN_INFO,
        ciphertext,
        b"",
    )
    .map_err(|_| PushError::Unopenable)?;
    match postcard::take_from_bytes::<PushTokenPlain>(&plain) {
        Ok((token, [])) => Ok(token),
        _ => Err(PushError::Malformed),
    }
}

/// What a host signs to ask for a wake-up: the postcard bytes of
/// `(WAKE_CONTEXT, key_id, SHA-256(sealed), at, request_id)`.
#[must_use]
pub fn wake_bytes(key_id: u32, sealed: &[u8], at: u64, request_id: &[u8; 16]) -> Vec<u8> {
    let hash: [u8; 32] = Sha256::digest(sealed).into();
    // A tuple of plain fields: postcard can't fail on it.
    postcard::to_allocvec(&(WAKE_CONTEXT, key_id, hash, at, request_id)).unwrap_or_default()
}

/// Sign a wake-up with the host's [Device key] secret (its endpoint id is
/// the public half).
#[must_use]
pub fn sign_wake(
    host_secret: &[u8; 32],
    key_id: u32,
    sealed: &[u8],
    at: u64,
    request_id: &[u8; 16],
) -> [u8; 64] {
    use ed25519_dalek::Signer as _;
    ed25519_dalek::SigningKey::from_bytes(host_secret)
        .sign(&wake_bytes(key_id, sealed, at, request_id))
        .to_bytes()
}

/// Whether `signature` is `host_id`'s over this wake-up.
#[must_use]
pub fn verify_wake(
    host_id: &[u8; 32],
    key_id: u32,
    sealed: &[u8],
    at: u64,
    request_id: &[u8; 16],
    signature: &[u8; 64],
) -> bool {
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(host_id) else {
        return false;
    };
    key.verify_strict(
        &wake_bytes(key_id, sealed, at, request_id),
        &ed25519_dalek::Signature::from_bytes(signature),
    )
    .is_ok()
}

/// A host's request to the sender, `POST /v1/wake`, as JSON with hex bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeRequest {
    pub key_id: u32,
    /// Hex of the sealed token.
    pub sealed: String,
    /// Unix seconds.
    pub at: u64,
    /// Hex of 16 random bytes.
    pub request_id: String,
    /// Hex of the host's endpoint id.
    pub host_id: String,
    /// Hex of the Ed25519 signature over [`wake_bytes`].
    pub signature: String,
}

/// The sender's key, `GET /v1/key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderKey {
    pub key_id: u32,
    /// Hex of the X25519 public key.
    pub public_key: String,
}

/// The host's side of the rule for waking phones: a session that newly
/// needs you, while no device is connected to see it, wakes each paired
/// phone that gave a token, at most once a minute each. What already needs
/// you when watching starts wakes nobody.
///
/// While a device is connected nothing is marked seen: a phone that locked
/// still looks connected until its link times out, so a session that comes
/// to need you then wakes the phone once the link is gone, if it still
/// needs you.
///
/// A wake that failed on the way ([`WakeOutcome::TryAgain`]) is tried again
/// after each wait in [`RETRY_WAITS_SECS`], while something still needs you
/// and no device is connected; then it is dropped.
#[derive(Debug, Default)]
pub struct WakePlanner {
    needing: std::collections::HashSet<String>,
    primed: bool,
    last_wake: std::collections::HashMap<[u8; 32], u64>,
    /// Phones whose last wake failed: how many times in a row.
    failures: std::collections::HashMap<[u8; 32], usize>,
    /// When each of those phones is tried again (Unix seconds).
    retry_at: std::collections::HashMap<[u8; 32], u64>,
}

/// The least time between two wake-ups of one phone, in seconds (the push
/// sender holds each phone to the same).
pub const WAKE_EVERY_SECS: u64 = 60;

/// The waits before each new try of a wake that failed, in seconds: three
/// more tries, all within two minutes of the first.
pub const RETRY_WAITS_SECS: [u64; 3] = [15, 30, 60];

/// What became of one wake-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeOutcome {
    /// The push sender handed the alert on.
    Sent,
    /// It failed on the way (no answer, or the sender or the push service
    /// failing): worth another try.
    TryAgain,
    /// Refused for a reason another try doesn't change.
    GiveUp,
}

/// What the push sender's answer means: its HTTP status, or `None` when it
/// didn't answer.
#[must_use]
pub fn wake_outcome(status: Option<u16>) -> WakeOutcome {
    match status {
        Some(202) => WakeOutcome::Sent,
        None => WakeOutcome::TryAgain,
        // Not 501: that sender can't reach this phone's push service at all.
        Some(status) if status >= 500 && status != 501 => WakeOutcome::TryAgain,
        Some(_) => WakeOutcome::GiveUp,
    }
}

impl WakePlanner {
    /// The sessions needing you now (`needing`), whether any device is
    /// connected, the phones with tokens, and the time (Unix seconds): the
    /// phones to wake now.
    pub fn observe(
        &mut self,
        needing: impl IntoIterator<Item = String>,
        device_connected: bool,
        phones: &[[u8; 32]],
        now: u64,
    ) -> Vec<[u8; 32]> {
        let needing: std::collections::HashSet<String> = needing.into_iter().collect();
        if !std::mem::replace(&mut self.primed, true) {
            self.needing = needing;
            return Vec::new();
        }
        if device_connected {
            // Kept for later, not marked seen; but what stopped needing you
            // is forgotten, so it can't wake anyone afterwards. The person
            // sees it on the connected device: no tries again.
            self.needing.retain(|id| needing.contains(id));
            self.drop_tries();
            return Vec::new();
        }
        let newly = needing.difference(&self.needing).next().is_some();
        self.needing = needing;
        if self.needing.is_empty() {
            self.drop_tries();
        }
        // A phone no longer paired is never tried again.
        self.failures.retain(|phone, _| phones.contains(phone));
        self.retry_at.retain(|phone, _| phones.contains(phone));
        let mut due = Vec::new();
        for &phone in phones {
            let fresh = newly
                && self
                    .last_wake
                    .get(&phone)
                    // A clock that went back counts as due, not as held.
                    .is_none_or(|&at| now < at || now - at >= WAKE_EVERY_SECS);
            if fresh {
                // A new reason to wake: its own tries.
                self.last_wake.insert(phone, now);
                self.failures.remove(&phone);
                self.retry_at.remove(&phone);
                due.push(phone);
            } else if self.retry_at.get(&phone).is_some_and(|&at| {
                // Again, a clock that went back counts as due.
                now >= at || at - now > RETRY_WAITS_SECS[RETRY_WAITS_SECS.len() - 1]
            }) {
                self.retry_at.remove(&phone);
                due.push(phone);
            }
        }
        due
    }

    /// What became of the wake of `phone` sent at `now`.
    pub fn sent(&mut self, phone: [u8; 32], outcome: WakeOutcome, now: u64) {
        if outcome != WakeOutcome::TryAgain {
            self.failures.remove(&phone);
            self.retry_at.remove(&phone);
            return;
        }
        let failed = self.failures.get(&phone).copied().unwrap_or(0);
        if let Some(wait) = RETRY_WAITS_SECS.get(failed) {
            self.failures.insert(phone, failed + 1);
            self.retry_at.insert(phone, now.saturating_add(*wait));
        } else {
            self.failures.remove(&phone);
            self.retry_at.remove(&phone);
        }
    }

    fn drop_tries(&mut self) {
        self.failures.clear();
        self.retry_at.clear();
    }

    /// Start watching afresh: remote access went off.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod planner {
        use super::super::{WakeOutcome, WakePlanner, RETRY_WAITS_SECS};

        const A: [u8; 32] = [1; 32];
        const B: [u8; 32] = [2; 32];

        const NOBODY: Vec<[u8; 32]> = Vec::new();

        fn ids(list: &[&str]) -> Vec<String> {
            list.iter().map(|id| (*id).to_string()).collect()
        }

        #[test]
        fn what_already_needs_you_when_watching_starts_wakes_nobody() {
            let mut planner = WakePlanner::default();
            assert_eq!(planner.observe(ids(&["s"]), false, &[A], 0), NOBODY);
        }

        #[test]
        fn a_session_that_newly_needs_you_wakes_every_phone_with_a_token() {
            let mut planner = WakePlanner::default();
            let _ = planner.observe(ids(&[]), false, &[A, B], 0);
            assert_eq!(
                planner.observe(ids(&["s"]), false, &[A, B], 100),
                vec![A, B]
            );
            assert_eq!(
                planner.observe(ids(&["s"]), false, &[A, B], 200),
                NOBODY,
                "still needing you is not new"
            );
        }

        #[test]
        fn nobody_is_woken_while_a_device_is_connected_but_it_waits_not_lost() {
            let mut planner = WakePlanner::default();
            let _ = planner.observe(ids(&[]), false, &[A], 0);
            assert_eq!(planner.observe(ids(&["s"]), true, &[A], 100), NOBODY);
            // The device went (a phone locked and its link timed out), and
            // the session still needs you: now the phone is woken.
            assert_eq!(planner.observe(ids(&["s"]), false, &[A], 200), vec![A]);
        }

        #[test]
        fn a_session_that_stopped_needing_you_while_a_device_watched_wakes_nobody() {
            let mut planner = WakePlanner::default();
            let _ = planner.observe(ids(&[]), false, &[A], 0);
            let _ = planner.observe(ids(&["s"]), true, &[A], 100);
            assert_eq!(planner.observe(ids(&[]), false, &[A], 200), NOBODY);
        }

        #[test]
        fn a_clock_that_went_back_does_not_hold_wakes_up() {
            let mut planner = WakePlanner::default();
            let _ = planner.observe(ids(&[]), false, &[A], 10_000);
            assert_eq!(planner.observe(ids(&["s"]), false, &[A], 10_000), vec![A]);
            let _ = planner.observe(ids(&[]), false, &[A], 6_400);
            assert_eq!(planner.observe(ids(&["s"]), false, &[A], 6_400), vec![A]);
        }

        #[test]
        fn a_phone_is_woken_at_most_once_a_minute() {
            let mut planner = WakePlanner::default();
            let _ = planner.observe(ids(&[]), false, &[A], 0);
            assert_eq!(planner.observe(ids(&["s"]), false, &[A], 100), vec![A]);
            assert_eq!(planner.observe(ids(&["s", "t"]), false, &[A], 130), NOBODY);
            let _ = planner.observe(ids(&[]), false, &[A], 140);
            assert_eq!(planner.observe(ids(&["s"]), false, &[A], 160), vec![A]);
        }

        /// Woken once for "s" at 100, with phones A and B.
        fn woken_at_100() -> WakePlanner {
            let mut planner = WakePlanner::default();
            let _ = planner.observe(ids(&[]), false, &[A, B], 0);
            assert_eq!(
                planner.observe(ids(&["s"]), false, &[A, B], 100),
                vec![A, B]
            );
            planner
        }

        #[test]
        fn a_wake_that_failed_is_tried_again_after_a_wait() {
            let mut planner = woken_at_100();
            planner.sent(A, WakeOutcome::TryAgain, 100);
            planner.sent(B, WakeOutcome::Sent, 100);
            assert_eq!(planner.observe(ids(&["s"]), false, &[A, B], 110), NOBODY);
            assert_eq!(
                planner.observe(ids(&["s"]), false, &[A, B], 115),
                vec![A],
                "only the phone whose wake failed, once its wait is over"
            );
            planner.sent(A, WakeOutcome::Sent, 115);
            assert_eq!(planner.observe(ids(&["s"]), false, &[A, B], 300), NOBODY);
        }

        #[test]
        fn a_failing_wake_is_tried_three_more_times_then_dropped() {
            let mut planner = woken_at_100();
            planner.sent(B, WakeOutcome::Sent, 100);
            let mut now = 100;
            planner.sent(A, WakeOutcome::TryAgain, now);
            for wait in RETRY_WAITS_SECS {
                now += wait;
                assert_eq!(planner.observe(ids(&["s"]), false, &[A, B], now), vec![A]);
                planner.sent(A, WakeOutcome::TryAgain, now);
            }
            assert!(now - 100 <= 120, "every try is within two minutes");
            assert_eq!(
                planner.observe(ids(&["s"]), false, &[A, B], now + 600),
                NOBODY
            );
        }

        #[test]
        fn a_wake_refused_for_good_is_not_tried_again() {
            let mut planner = woken_at_100();
            planner.sent(A, WakeOutcome::GiveUp, 100);
            planner.sent(B, WakeOutcome::Sent, 100);
            assert_eq!(planner.observe(ids(&["s"]), false, &[A, B], 200), NOBODY);
        }

        #[test]
        fn no_try_again_once_nothing_needs_you() {
            let mut planner = woken_at_100();
            planner.sent(A, WakeOutcome::TryAgain, 100);
            assert_eq!(planner.observe(ids(&[]), false, &[A, B], 120), NOBODY);
            assert_eq!(
                planner.observe(ids(&[]), false, &[A, B], 200),
                NOBODY,
                "and it doesn't come back later"
            );
        }

        #[test]
        fn no_try_again_while_a_device_is_connected() {
            let mut planner = woken_at_100();
            planner.sent(A, WakeOutcome::TryAgain, 100);
            assert_eq!(planner.observe(ids(&["s"]), true, &[A, B], 120), NOBODY);
            assert_eq!(
                planner.observe(ids(&["s"]), false, &[A, B], 200),
                NOBODY,
                "the person saw it on the device that was connected"
            );
        }

        #[test]
        fn no_try_again_for_a_phone_that_is_no_longer_paired() {
            let mut planner = woken_at_100();
            planner.sent(A, WakeOutcome::TryAgain, 100);
            assert_eq!(planner.observe(ids(&["s"]), false, &[B], 120), NOBODY);
            assert_eq!(planner.observe(ids(&["s"]), false, &[A, B], 200), NOBODY);
        }

        #[test]
        fn what_the_senders_answer_means() {
            use super::super::wake_outcome;
            assert_eq!(wake_outcome(Some(202)), WakeOutcome::Sent);
            // No answer, or the sender or Apple or Google failing: worth a
            // second try.
            assert_eq!(wake_outcome(None), WakeOutcome::TryAgain);
            assert_eq!(wake_outcome(Some(502)), WakeOutcome::TryAgain);
            assert_eq!(wake_outcome(Some(503)), WakeOutcome::TryAgain);
            // Refused for a reason a second try doesn't change.
            for status in [400, 401, 404, 410, 422, 429, 501] {
                assert_eq!(wake_outcome(Some(status)), WakeOutcome::GiveUp, "{status}");
            }
        }

        #[test]
        fn starting_over_watches_afresh() {
            let mut planner = WakePlanner::default();
            let _ = planner.observe(ids(&[]), false, &[A], 0);
            planner.reset();
            assert_eq!(planner.observe(ids(&["s"]), false, &[A], 100), NOBODY);
        }
    }

    const SECRET: [u8; 32] = [7; 32];
    const HOST: [u8; 32] = [9; 32];

    fn plain() -> PushTokenPlain {
        PushTokenPlain {
            token: "abc".into(),
            platform: Platform::Fcm,
            host_id: [1; 32],
            expires: 5,
        }
    }

    #[test]
    fn a_token_opens_only_with_the_senders_secret_and_untouched() {
        let sealed = seal_push_token(&push_public_key(&SECRET), &plain()).expect("seals");
        assert_eq!(open_push_token(&SECRET, &sealed), Ok(plain()));
        assert_eq!(
            open_push_token(&[8; 32], &sealed),
            Err(PushError::Unopenable)
        );
        let mut tampered = sealed.clone();
        *tampered.last_mut().expect("bytes") ^= 1;
        assert_eq!(
            open_push_token(&SECRET, &tampered),
            Err(PushError::Unopenable)
        );
    }

    #[test]
    fn a_sealed_token_too_short_or_too_long_is_not_opened() {
        assert_eq!(
            open_push_token(&SECRET, &[0; 32]),
            Err(PushError::Unopenable)
        );
        assert_eq!(
            open_push_token(&SECRET, &vec![0; MAX_SEALED + 1]),
            Err(PushError::Unopenable)
        );
    }

    #[test]
    fn two_seals_of_one_token_differ() {
        let public = push_public_key(&SECRET);
        assert_ne!(
            seal_push_token(&public, &plain()),
            seal_push_token(&public, &plain())
        );
    }

    #[test]
    fn a_wake_verifies_only_for_its_signer_and_its_fields() {
        let host_id = ed25519_dalek::SigningKey::from_bytes(&HOST)
            .verifying_key()
            .to_bytes();
        let id = [3; 16];
        let signature = sign_wake(&HOST, 1, b"sealed", 100, &id);
        assert!(verify_wake(&host_id, 1, b"sealed", 100, &id, &signature));
        assert!(!verify_wake(&[1; 32], 1, b"sealed", 100, &id, &signature));
        assert!(!verify_wake(&host_id, 2, b"sealed", 100, &id, &signature));
        assert!(!verify_wake(&host_id, 1, b"other", 100, &id, &signature));
        assert!(!verify_wake(&host_id, 1, b"sealed", 101, &id, &signature));
        assert!(!verify_wake(
            &host_id, 1, b"sealed", 100, &[4; 16], &signature
        ));
    }
}
