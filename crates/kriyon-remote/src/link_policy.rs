//! The rules the network link follows, kept pure so they're tested without a
//! network (spec §2, §4, §5): close codes, the device's reconnect backoff, its
//! heartbeat watch, the host's limit on handshakes from unpaired devices, and
//! one pending [Pairing].

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use crate::message::{EndpointId, RefuseReason, Role};
use crate::pairing::{proof_matches, PairingSecret};

/// Why the host closed a connection, as the QUIC application close code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseCode {
    /// The device isn't paired, or was removed. The device stops retrying.
    NotPaired = 1,
    /// `kriyon/pair/1` while no pairing is pending.
    NoPairing = 2,
    /// A message the codec refused.
    ProtocolError = 3,
    /// The device stopped reading its control stream.
    TooSlow = 4,
    /// The device's protocol is older than the host accepts.
    TooOld = 5,
    /// The host is going away (remote access turned off, app quitting).
    HostClosing = 6,
}

impl CloseCode {
    /// The code a closed connection carries, if it is one of ours.
    #[must_use]
    pub fn from_code(code: u64) -> Option<Self> {
        [
            Self::NotPaired,
            Self::NoPairing,
            Self::ProtocolError,
            Self::TooSlow,
            Self::TooOld,
            Self::HostClosing,
        ]
        .into_iter()
        .find(|known| *known as u64 == code)
    }
}

/// How often the host sends `Heartbeat`.
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(7);

/// How long a device waits for a heartbeat before it shows "Disconnected,
/// reconnecting" and turns typing off: two missed heartbeats, not one, so a
/// poor network's lost beat is no alarm, yet a computer that went away shows
/// within about 20 s.
pub const HEARTBEAT_LOST_AFTER: Duration = Duration::from_secs(20);

/// The longest wait between reconnects while a host is newly unreachable.
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// The longest wait between reconnects to a host unreachable for minutes:
/// most likely off, so a phone's data isn't spent dialing it every 30 s.
pub const MAX_BACKOFF_OFFLINE: Duration = Duration::from_secs(300);

/// Tries at [`MAX_BACKOFF`] or less before waits grow to
/// [`MAX_BACKOFF_OFFLINE`]: about two and a half minutes of quick tries.
const QUICK_TRIES: u32 = 9;

/// A device's watch on the host's heartbeat.
#[derive(Clone, Copy, Debug)]
pub struct HeartbeatWatch {
    last: Instant,
    lost_after: Duration,
}

impl HeartbeatWatch {
    /// Start watching on connect.
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self::with_window(now, HEARTBEAT_LOST_AFTER)
    }

    /// Start watching, counting the host lost after `lost_after` of quiet
    /// instead of [`HEARTBEAT_LOST_AFTER`]: for tests that can't wait 20 s.
    #[must_use]
    pub fn with_window(now: Instant, lost_after: Duration) -> Self {
        Self {
            last: now,
            lost_after,
        }
    }

    /// A heartbeat arrived.
    pub fn beat(&mut self, now: Instant) {
        self.last = self.last.max(now);
    }

    /// No heartbeat for the window (normally [`HEARTBEAT_LOST_AFTER`]).
    #[must_use]
    pub fn lost(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last) >= self.lost_after
    }
}

/// The device's wait between reconnects: 1 s, doubling to [`MAX_BACKOFF`]
/// for about two and a half minutes, then doubling again to
/// [`MAX_BACKOFF_OFFLINE`]. A network change or the app coming to the front
/// retries at once (the caller skips the wait); a connection that worked
/// starts it over.
#[derive(Clone, Copy, Debug, Default)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// How long to wait before the next try, counting this failure.
    pub fn next_delay(&mut self) -> Duration {
        let doubled = |from: Duration, times: u32, max: Duration| {
            1_u32
                .checked_shl(times)
                .and_then(|factor| from.checked_mul(factor))
                .map_or(max, |delay| delay.min(max))
        };
        let delay = if self.failures < QUICK_TRIES {
            doubled(Duration::from_secs(1), self.failures, MAX_BACKOFF)
        } else {
            doubled(
                MAX_BACKOFF,
                self.failures - QUICK_TRIES + 1,
                MAX_BACKOFF_OFFLINE,
            )
        };
        self.failures = self.failures.saturating_add(1);
        delay
    }

    /// A connection worked: the next failure waits 1 s again.
    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

/// Counts events per key in a fixed window that starts at the key's first
/// event, and says when a key has had too many. The host feeds it the source address of each handshake it
/// refused as unpaired, and ignores new handshakes from an address over the
/// limit, so a stranger can't make it do handshakes nonstop.
/// How many keys a [`RateLimit`] holds before it drops expired ones.
const PRUNE_AT: usize = 1024;

#[derive(Debug)]
pub struct RateLimit<K> {
    per_window: u32,
    window: Duration,
    seen: HashMap<K, (Instant, u32)>,
}

impl<K: Hash + Eq> RateLimit<K> {
    #[must_use]
    pub fn new(per_window: u32, window: Duration) -> Self {
        Self {
            per_window,
            window,
            seen: HashMap::new(),
        }
    }

    /// Record one event for `key` at `now`.
    pub fn record(&mut self, key: K, now: Instant) {
        let window = self.window;
        // Forget sources whose window is over now and then, so the map stays
        // small without a scan on every event.
        if self.seen.len() >= PRUNE_AT {
            self.seen
                .retain(|_, (start, _)| now.saturating_duration_since(*start) < window);
        }
        let entry = self.seen.entry(key).or_insert((now, 0));
        if now.saturating_duration_since(entry.0) >= window {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
    }

    /// Whether `key` is over the limit at `now`.
    #[must_use]
    pub fn over(&self, key: &K, now: Instant) -> bool {
        self.seen.get(key).is_some_and(|(start, count)| {
            now.saturating_duration_since(*start) < self.window && *count >= self.per_window
        })
    }

    /// Count one more event for `key` at `now`, unless it is over the limit
    /// already: for what is answered or recorded only up to the limit, with
    /// one word said when the limit is reached.
    pub fn count(&mut self, key: &K, now: Instant) -> Counted
    where
        K: Clone,
    {
        if self.over(key, now) {
            return Counted::Over;
        }
        self.record(key.clone(), now);
        if self.over(key, now) {
            Counted::Last
        } else {
            Counted::Within
        }
    }
}

/// What [`RateLimit::count`] made of one more event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counted {
    /// Counted, within the limit.
    Within,
    /// Counted, and the last the window allows: say once that more follow
    /// uncounted.
    Last,
    /// Over the limit: not counted.
    Over,
}

/// Refusals answered to one device per [`REFUSAL_WINDOW`] (spec §8): past
/// that, a device sending what it may not goes unanswered for a while, so a
/// broken or hostile one can't keep the host busy answering.
pub const REFUSALS_PER_WINDOW: u32 = 20;

/// The window [`REFUSALS_PER_WINDOW`] counts in.
pub const REFUSAL_WINDOW: Duration = Duration::from_secs(10);

/// How long a pairing QR code stays good.
pub const PAIRING_VALID_FOR: Duration = Duration::from_mins(5);

/// Wrong pairing codes before the secret is burned.
pub const CODE_TRIES: u32 = 3;

/// What happened to a code the person typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeCheck {
    /// Right: store the device with this role and send `Paired`.
    Paired { device: EndpointId, role: Role },
    /// Wrong; this many tries are left.
    Wrong { tries_left: u32 },
    /// Wrong too often, or the pairing is over: start again with a new QR.
    Burned,
}

/// A pace for something a device may ask as often as it likes but that costs
/// the host each time (a session's earlier output, its screen on opening
/// it): the first `burst` are taken up at once, the rest one every `every`.
/// One that comes too soon is held, never dropped or refused, so a device
/// that keeps the pace never notices and one that doesn't only waits.
#[derive(Clone, Debug)]
pub struct Pace {
    every: Duration,
    burst: u32,
    /// When the next one would be on pace.
    next: Option<Instant>,
}

impl Pace {
    /// One every `every`, after the first `burst` (at least one).
    #[must_use]
    pub fn new(every: Duration, burst: u32) -> Self {
        Self {
            every,
            burst: burst.max(1),
            next: None,
        }
    }

    /// How long to hold one that arrived at `now` before taking it up.
    pub fn hold(&mut self, now: Instant) -> Duration {
        let at = self.next.map_or(now, |next| next.max(now));
        self.next = Some(at + self.every);
        at.saturating_duration_since(now)
            .saturating_sub(self.every * (self.burst - 1))
    }
}

/// The one pending [Pairing]: its secret, the role the person chose, and who
/// has taken it.
#[derive(Debug)]
pub struct PendingPairing {
    secret: PairingSecret,
    role: Role,
    expires_at: Instant,
    taken_by: Option<EndpointId>,
    tries_left: u32,
}

impl PendingPairing {
    #[must_use]
    pub fn new(secret: PairingSecret, role: Role, now: Instant) -> Self {
        Self {
            secret,
            role,
            expires_at: now + PAIRING_VALID_FOR,
            taken_by: None,
            tries_left: CODE_TRIES,
        }
    }

    /// An [Account pairing] (ADR-0067): taken by `device` from the start,
    /// whose relay account the host checked. `secret` is fresh and never
    /// leaves the host: it only tells this pairing from a newer one. The
    /// code and its tries work as for a QR pairing.
    #[must_use]
    pub fn taken(secret: PairingSecret, role: Role, device: EndpointId, now: Instant) -> Self {
        Self {
            taken_by: Some(device),
            ..Self::new(secret, role, now)
        }
    }

    #[must_use]
    pub fn secret(&self) -> &PairingSecret {
        &self.secret
    }

    /// The role the person chose for the device that pairs.
    #[must_use]
    pub fn role(&self) -> Role {
        self.role
    }

    /// How long the pairing has left at `now`: zero once it expired or was
    /// burned.
    #[must_use]
    pub fn time_left(&self, now: Instant) -> Duration {
        if self.tries_left == 0 {
            return Duration::ZERO;
        }
        self.expires_at.saturating_duration_since(now)
    }

    /// The device whose proof took this pairing, if one has.
    #[must_use]
    pub fn taken_by(&self) -> Option<EndpointId> {
        self.taken_by
    }

    /// Whether the pairing still takes connections.
    #[must_use]
    pub fn open(&self, now: Instant) -> bool {
        now < self.expires_at && self.tries_left > 0
    }

    /// Whether an [Account pairing] asked by `device` at `now` may take
    /// this pairing's place, as a new QR code would. Not while another
    /// device holds it: the person may be typing that device's code, and
    /// would be left with a code that pairs nothing.
    #[must_use]
    pub fn gives_way_to(&self, device: &EndpointId, now: Instant) -> bool {
        !self.open(now) || self.taken_by.is_none_or(|taker| taker == *device)
    }

    /// A device sent its proof. The first right one takes the pairing; a
    /// wrong one doesn't use it up.
    ///
    /// # Errors
    /// [`RefuseReason::NotPaired`]: expired, burned, taken by another device,
    /// or a wrong proof.
    pub fn take(
        &mut self,
        device: &EndpointId,
        host: &EndpointId,
        proof: &[u8],
        now: Instant,
    ) -> Result<(), RefuseReason> {
        let free = self.taken_by.is_none_or(|taker| taker == *device);
        if self.open(now) && free && proof_matches(&self.secret, device, host, proof) {
            self.taken_by = Some(*device);
            Ok(())
        } else {
            Err(RefuseReason::NotPaired)
        }
    }

    /// The person typed `entered`; `expected` is the code derived from the
    /// connection of the device that took the pairing.
    pub fn check_code(&mut self, entered: &str, expected: &str, now: Instant) -> CodeCheck {
        let Some(device) = self.taken_by.filter(|_| self.open(now)) else {
            self.tries_left = 0;
            return CodeCheck::Burned;
        };
        if same_code(entered, expected) {
            // Used: nothing else pairs with this secret.
            self.tries_left = 0;
            return CodeCheck::Paired {
                device,
                role: self.role,
            };
        }
        self.tries_left -= 1;
        if self.tries_left == 0 {
            CodeCheck::Burned
        } else {
            CodeCheck::Wrong {
                tries_left: self.tries_left,
            }
        }
    }
}

/// Compare two codes without stopping at the first differing byte.
fn same_code(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0_u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

/// What a closed link means, in words a person reads, with what to do: the
/// same on the desktop and the phone. `None` is a close without our code.
#[must_use]
pub fn close_words(code: Option<CloseCode>) -> &'static str {
    match code {
        Some(CloseCode::NotPaired) => {
            "This device isn't paired with that computer any more. Pair it again."
        }
        Some(CloseCode::NoPairing) => {
            "This pairing code has expired or was already used. Make a new one on the computer."
        }
        Some(CloseCode::ProtocolError) => {
            "That computer and this device didn't understand each other. Update Kriyon on both."
        }
        Some(CloseCode::TooSlow) => {
            "The link was too slow, so the computer let it go. Kriyon will try again."
        }
        Some(CloseCode::TooOld) => "Update Kriyon on this device to use that computer.",
        Some(CloseCode::HostClosing) => {
            "That computer turned off remote access, or Kriyon closed there."
        }
        None => "The link to that computer closed. Kriyon will try again.",
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn what_is_paced_is_taken_up_one_at_a_time_and_never_dropped() {
        let every = secs(1);
        let t = Instant::now();
        let mut pace = Pace::new(every, 1);
        assert_eq!(pace.hold(t), Duration::ZERO, "the first: at once");
        assert_eq!(pace.hold(t), every, "the next waits its turn");
        assert_eq!(pace.hold(t), every * 2, "each a second after");
        // Long after: at once again.
        let later = t + every * 10;
        assert_eq!(pace.hold(later), Duration::ZERO);
        assert_eq!(pace.hold(later + every / 4), every / 4 * 3);
    }

    #[test]
    fn a_pace_with_a_burst_takes_up_the_first_few_at_once() {
        let every = secs(1);
        let t = Instant::now();
        let mut pace = Pace::new(every, 3);
        for _ in 0..3 {
            assert_eq!(pace.hold(t), Duration::ZERO, "within the burst");
        }
        assert_eq!(pace.hold(t), every, "past it: one a second");
        assert_eq!(pace.hold(t), every * 2);
        // The burst comes back as time passes without asks.
        let later = t + every * 20;
        for _ in 0..3 {
            assert_eq!(pace.hold(later), Duration::ZERO);
        }
        assert_eq!(pace.hold(later), every);
    }

    #[test]
    fn an_account_pairing_never_takes_the_place_of_one_another_device_holds() {
        let now = Instant::now();
        // A QR code nobody scanned yet gives way, as it would to a new QR.
        let untaken = PendingPairing::new([7; 32], Role::Viewer, now);
        assert!(untaken.gives_way_to(&[3; 32], now));
        // One a device took doesn't: the person may be typing its code.
        let held = PendingPairing::taken([7; 32], Role::Controller, [2; 32], now);
        assert!(!held.gives_way_to(&[3; 32], now));
        assert!(
            held.gives_way_to(&[2; 32], now),
            "its own device asks again"
        );
        // Once it is over, anyone's does.
        assert!(held.gives_way_to(&[3; 32], now + PAIRING_VALID_FOR));
    }

    #[test]
    fn an_account_pairing_is_taken_by_its_device_and_checked_like_any() {
        let now = Instant::now();
        let mut pairing = PendingPairing::taken([7; 32], Role::Controller, [2; 32], now);
        assert_eq!(pairing.taken_by(), Some([2; 32]));
        assert!(pairing.open(now));
        // No proof takes it from the device it was made for.
        assert_eq!(
            pairing.take(&[3; 32], &[1; 32], &[0; 32], now),
            Err(RefuseReason::NotPaired)
        );
        assert_eq!(
            pairing.check_code("000000", "123456", now),
            CodeCheck::Wrong { tries_left: 2 }
        );
        assert_eq!(
            pairing.check_code("123456", "123456", now),
            CodeCheck::Paired {
                device: [2; 32],
                role: Role::Controller
            }
        );
    }

    use super::*;
    use crate::pairing::pair_proof;

    const HOST: EndpointId = [2; 32];
    const PHONE: EndpointId = [1; 32];
    const THIEF: EndpointId = [9; 32];
    const SECRET: PairingSecret = [7; 32];

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn close_codes_read_back() {
        for code in [
            CloseCode::NotPaired,
            CloseCode::NoPairing,
            CloseCode::ProtocolError,
            CloseCode::TooSlow,
            CloseCode::TooOld,
            CloseCode::HostClosing,
        ] {
            assert_eq!(CloseCode::from_code(code as u64), Some(code));
        }
        assert_eq!(CloseCode::from_code(0), None);
        assert_eq!(CloseCode::from_code(99), None);
    }

    #[test]
    fn every_close_says_in_plain_words_what_happened_and_what_to_do() {
        assert_eq!(
            close_words(Some(CloseCode::NoPairing)),
            "This pairing code has expired or was already used. Make a new one on the computer."
        );
        assert_eq!(
            close_words(Some(CloseCode::NotPaired)),
            "This device isn't paired with that computer any more. Pair it again."
        );
        for code in [
            None,
            Some(CloseCode::NotPaired),
            Some(CloseCode::NoPairing),
            Some(CloseCode::ProtocolError),
            Some(CloseCode::TooSlow),
            Some(CloseCode::TooOld),
            Some(CloseCode::HostClosing),
        ] {
            let words = close_words(code);
            assert!(words.ends_with('.'), "{words}");
            assert!(!words.contains("Some("), "{words}");
            assert!(!words.contains("Code"), "{words}");
        }
    }

    #[test]
    fn a_device_counts_the_host_lost_after_twenty_quiet_seconds() {
        let t = Instant::now();
        let mut watch = HeartbeatWatch::new(t);
        assert!(!watch.lost(t + secs(19)));
        watch.beat(t + secs(14));
        assert!(!watch.lost(t + secs(33)));
        assert!(watch.lost(t + secs(34)));
    }

    /// A computer that goes away is noticed within about 20 s, yet one
    /// heartbeat lost on a poor network is no alarm: two must go missing.
    #[test]
    fn one_missed_heartbeat_is_no_alarm_but_a_gone_host_shows_within_twenty_seconds() {
        assert_eq!(HEARTBEAT_EVERY, secs(7));
        assert_eq!(HEARTBEAT_LOST_AFTER, secs(20));
        assert!(HEARTBEAT_LOST_AFTER > HEARTBEAT_EVERY * 2);
        assert!(HEARTBEAT_LOST_AFTER <= HEARTBEAT_EVERY * 3);
    }

    /// Quick tries for the first two minutes or so, as a host back from a
    /// short sleep or a network change wants; then slower to five minutes,
    /// so a computer that is off doesn't cost a phone's data every 30 s.
    #[test]
    fn reconnects_back_off_to_thirty_seconds_then_to_five_minutes_and_start_over_after_success() {
        let mut backoff = Backoff::default();
        let delays: Vec<u64> = (0..14).map(|_| backoff.next_delay().as_secs()).collect();
        assert_eq!(
            delays,
            [1, 2, 4, 8, 16, 30, 30, 30, 30, 60, 120, 240, 300, 300]
        );
        backoff.reset();
        assert_eq!(backoff.next_delay(), secs(1));
    }

    #[test]
    fn events_are_counted_up_to_the_limit_and_the_last_one_says_so() {
        let t = Instant::now();
        let mut limit = RateLimit::new(3, secs(60));
        assert_eq!(limit.count(&"phone", t), Counted::Within);
        assert_eq!(limit.count(&"phone", t), Counted::Within);
        assert_eq!(limit.count(&"phone", t), Counted::Last);
        assert_eq!(limit.count(&"phone", t + secs(59)), Counted::Over);
        assert_eq!(limit.count(&"laptop", t), Counted::Within, "its own count");
        // The window over: counted again, from one.
        assert_eq!(limit.count(&"phone", t + secs(60)), Counted::Within);
    }

    #[test]
    fn a_source_over_the_limit_is_refused_until_its_minute_passes() {
        let t = Instant::now();
        let mut limit = RateLimit::new(3, secs(60));
        for _ in 0..3 {
            assert!(!limit.over(&"10.0.0.9", t));
            limit.record("10.0.0.9", t);
        }
        assert!(limit.over(&"10.0.0.9", t + secs(59)));
        assert!(!limit.over(&"10.0.0.8", t), "another source is not limited");
        assert!(!limit.over(&"10.0.0.9", t + secs(60)));
        // A new window counts from zero, and the limit applies in it again.
        let later = t + secs(61);
        limit.record("10.0.0.9", later);
        assert!(!limit.over(&"10.0.0.9", later));
        limit.record("10.0.0.9", later);
        limit.record("10.0.0.9", later);
        assert!(limit.over(&"10.0.0.9", later));
    }

    fn proof(device: &EndpointId) -> [u8; 32] {
        pair_proof(&SECRET, device, &HOST)
    }

    #[test]
    fn the_first_right_proof_takes_the_pairing() {
        let t = Instant::now();
        let mut p = PendingPairing::new(SECRET, Role::Controller, t);
        assert!(p.open(t));
        assert_eq!(p.taken_by(), None);
        assert_eq!(p.take(&PHONE, &HOST, &proof(&PHONE), t), Ok(()));
        assert_eq!(p.taken_by(), Some(PHONE));
        // A leaked QR used second gets nothing.
        assert_eq!(
            p.take(&THIEF, &HOST, &proof(&THIEF), t),
            Err(RefuseReason::NotPaired)
        );
    }

    #[test]
    fn a_wrong_proof_does_not_use_up_the_pairing() {
        let t = Instant::now();
        let mut p = PendingPairing::new(SECRET, Role::Viewer, t);
        assert_eq!(
            p.take(&THIEF, &HOST, &[0; 32], t),
            Err(RefuseReason::NotPaired)
        );
        assert_eq!(p.take(&PHONE, &HOST, &proof(&PHONE), t), Ok(()));
    }

    #[test]
    fn a_pairing_expires_after_five_minutes() {
        let t = Instant::now();
        let mut p = PendingPairing::new(SECRET, Role::Viewer, t);
        let late = t + PAIRING_VALID_FOR;
        assert!(!p.open(late));
        assert_eq!(p.time_left(t), PAIRING_VALID_FOR);
        assert_eq!(p.time_left(late), Duration::ZERO);
        assert_eq!(
            p.take(&PHONE, &HOST, &proof(&PHONE), late),
            Err(RefuseReason::NotPaired)
        );
    }

    #[test]
    fn the_right_code_pairs_the_device_with_the_chosen_role() {
        let t = Instant::now();
        let mut p = PendingPairing::new(SECRET, Role::Controller, t);
        p.take(&PHONE, &HOST, &proof(&PHONE), t).expect("taken");
        assert_eq!(
            p.check_code("123456", "123456", t),
            CodeCheck::Paired {
                device: PHONE,
                role: Role::Controller
            }
        );
        assert!(!p.open(t), "used");
    }

    #[test]
    fn three_wrong_codes_burn_the_secret() {
        let t = Instant::now();
        let mut p = PendingPairing::new(SECRET, Role::Controller, t);
        p.take(&PHONE, &HOST, &proof(&PHONE), t).expect("taken");
        assert_eq!(
            p.check_code("000000", "123456", t),
            CodeCheck::Wrong { tries_left: 2 }
        );
        assert_eq!(
            p.check_code("000001", "123456", t),
            CodeCheck::Wrong { tries_left: 1 }
        );
        assert_eq!(p.check_code("000002", "123456", t), CodeCheck::Burned);
        assert_eq!(p.check_code("123456", "123456", t), CodeCheck::Burned);
        assert!(!p.open(t));
    }

    #[test]
    fn a_code_before_any_device_took_the_pairing_pairs_nothing() {
        let t = Instant::now();
        let mut p = PendingPairing::new(SECRET, Role::Controller, t);
        assert_eq!(p.check_code("123456", "123456", t), CodeCheck::Burned);
    }

    #[test]
    fn a_code_after_expiry_pairs_nothing() {
        let t = Instant::now();
        let mut p = PendingPairing::new(SECRET, Role::Controller, t);
        p.take(&PHONE, &HOST, &proof(&PHONE), t).expect("taken");
        assert_eq!(
            p.check_code("123456", "123456", t + PAIRING_VALID_FOR),
            CodeCheck::Burned
        );
    }
}
