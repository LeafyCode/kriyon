//! [Session fan-out]: one session's screen stream, served to every [Remote
//! device] that has it open (spec §6).
//!
//! The host numbers the session's output once ([`ScreenSeq`]), compresses each
//! update once, and queues it for every device that is following. A device
//! starts, and restarts after a [Skip ahead], a resync or a new [Session run],
//! from a [Screen snapshot] the [PTY daemon] makes for it alone
//! (`RequestSnapshot { id }`). Until that snapshot arrives the device gets no
//! updates: the snapshot already shows them. Each ask uses a fresh requester
//! id, so an answer to an older ask is ignored.
//!
//! Output is coalesced: the session's chunks wait at most [`COALESCE`] (or
//! until [`FLUSH_AT`] bytes, a snapshot's end or a dialog change) and go as
//! one update, so a busy TUI's many small redraws cost one frame, not dozens.
//!
//! Pure: the caller feeds it the daemon's events in order, sends the asks to
//! the daemon, and drains each device's queue onto its stream.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::codec::encode;
use crate::compress::{snapshot_messages, CompressError, Kind, Packer, SnapshotHead, StreamPacker};
use crate::message::{EndpointId, ToDevice};
use crate::queue::{Next, SessionQueue};
use crate::screen::{ResyncGate, ScreenSeq};

/// A snapshot requester's id on the daemon socket.
pub type RequesterId = u32;

/// What popping a device's queue gave.
#[derive(Debug, PartialEq, Eq)]
pub enum Pop {
    /// An encoded message to write to the device's stream.
    Frame(Vec<u8>),
    /// The device's queue skipped ahead: ask the daemon for a snapshot for it
    /// under this requester id.
    Ask(RequesterId),
    /// Nothing to send.
    Empty,
    /// Nothing to send yet: output is waiting to be coalesced. Pop again at
    /// this time (or when woken), after [`SessionFanout::flush_due`].
    Wait(Instant),
}

/// The longest output waits to be coalesced into one update: at most one
/// update this often per session, and none later than this behind its
/// output. Output after a quiet spell goes at once.
pub const COALESCE: Duration = Duration::from_millis(100);

/// Output waiting this many bytes goes at once, however soon.
pub const FLUSH_AT: usize = 32 * 1024;

/// A fresh requester id from `counter`, never 0 or `u32::MAX` (the host's
/// own window's).
fn next_requester(counter: &mut u32) -> RequesterId {
    let id = *counter;
    *counter = match id.wrapping_add(1) {
        0 | u32::MAX => 1,
        next => next,
    };
    id
}

/// One device's place in the stream.
struct DeviceStream {
    queue: SessionQueue,
    resync: ResyncGate,
    /// Asked the daemon for a snapshot for this device and not had it yet:
    /// until then it gets no updates, which the snapshot will show.
    awaiting: Option<Awaiting>,
    /// Its snapshot came and is being packed elsewhere: updates made since
    /// wait here, to follow it in order.
    held: Option<Held>,
    /// Its queue was dropped since [`SessionFanout::dropped`] last said so:
    /// what else was queued for it (readable-view entries) is gone too.
    dropped: bool,
    /// It wants the screen. Off (reading entries only), it gets no
    /// snapshot and no updates, but still has the session open.
    screen: bool,
    /// The newest update `seq` given to it in this run (a snapshot's, or an
    /// update's queued or held): what it can have drawn, at most.
    sent_seq: Option<u64>,
    /// Its updates go streamed ([`crate::compress::streams_updates`]),
    /// through `packer`: made anew with each snapshot it is sent, so what
    /// follows a snapshot refers only to what came after it.
    streamed: bool,
    packer: Option<StreamPacker>,
}

/// Updates waiting for the snapshot of `requester` to be packed.
#[derive(Debug)]
struct Held {
    requester: RequesterId,
    frames: Vec<Vec<u8>>,
    bytes: usize,
}

/// A device's snapshot, to be compressed and framed (off the daemon's
/// reader thread: compressing a big screen takes a while), then handed back
/// with [`SessionFanout::snapshot_packed`].
#[derive(Debug)]
pub struct SnapshotToPack {
    pub device: EndpointId,
    /// The ask it answers: a pack for an ask since replaced is dropped.
    pub requester: RequesterId,
    pub head: SnapshotHead,
    pub bytes: Vec<u8>,
}

/// Compress and frame a snapshot: what [`SessionFanout::snapshot_packed`]
/// queues. `None` when it can't be.
#[must_use]
pub fn pack_snapshot(packer: &mut Packer, snapshot: &SnapshotToPack) -> Option<Vec<Vec<u8>>> {
    let compressed = packer.pack(Kind::Snapshot, &snapshot.bytes).ok()?;
    snapshot_messages(snapshot.head, &compressed)
        .iter()
        .map(|message| encode(message).ok())
        .collect()
}

/// A snapshot asked for, and the parts of it received so far.
struct Awaiting {
    requester: RequesterId,
    skipped: bool,
    bytes: Vec<u8>,
}

/// One session's screen stream for every device that has it open.
pub struct SessionFanout {
    limit: usize,
    /// `None` until the daemon names its run: an older daemon never does, and
    /// can't answer a snapshot request either.
    seq: Option<ScreenSeq>,
    dialog_generation: Option<u64>,
    devices: HashMap<EndpointId, DeviceStream>,
    next_requester: RequesterId,
    packer: Packer,
    /// How long output may wait to be coalesced ([`COALESCE`]).
    coalesce: Duration,
    /// Output not yet sent as an update.
    pending: Vec<u8>,
    /// When the last update went.
    flushed_at: Option<Instant>,
}

impl SessionFanout {
    /// A fan-out whose per-device queues hold up to `limit` bytes.
    ///
    /// # Errors
    /// When zstd can't make a compression context.
    pub fn new(limit: usize) -> Result<Self, CompressError> {
        Ok(Self {
            limit,
            seq: None,
            dialog_generation: None,
            devices: HashMap::new(),
            next_requester: 1,
            packer: Packer::new()?,
            coalesce: COALESCE,
            pending: Vec::new(),
            flushed_at: None,
        })
    }

    /// This fan-out, coalescing output for at most `window` (zero: every
    /// chunk is its own update).
    #[must_use]
    pub fn with_coalesce(mut self, window: Duration) -> Self {
        self.coalesce = window;
        self
    }

    /// Start `device` over from a snapshot: the requester id to ask for.
    fn ask(&mut self, device: &EndpointId, skipped: bool) -> Option<RequesterId> {
        let stream = self.devices.get_mut(device)?;
        if !stream.screen {
            return None;
        }
        let requester = next_requester(&mut self.next_requester);
        // A snapshot being packed for it is no longer wanted.
        stream.held = None;
        stream.awaiting = Some(Awaiting {
            requester,
            skipped,
            bytes: Vec::new(),
        });
        Some(requester)
    }

    /// Start every device over: the requester ids to ask for.
    fn ask_all(&mut self, skipped: bool) -> Vec<RequesterId> {
        let devices: Vec<EndpointId> = self.devices.keys().copied().collect();
        devices
            .iter()
            .filter_map(|device| self.ask(device, skipped))
            .collect()
    }

    /// The daemon's [Session run]. A new run numbers from 0 again, so every
    /// device starts over from a snapshot: the requester ids to ask for.
    pub fn hello(&mut self, run: u64) -> Vec<RequesterId> {
        if self.seq.as_ref().is_some_and(|seq| seq.run() == run) {
            return Vec::new();
        }
        self.seq = Some(ScreenSeq::new(run));
        // The old run's output: every device starts over from a snapshot.
        self.pending.clear();
        // Another daemon counts its dialogs afresh, and its updates.
        self.dialog_generation = None;
        for stream in self.devices.values_mut() {
            stream.sent_seq = None;
        }
        // A screen names the run in its snapshot; one off is told it.
        let off: Vec<EndpointId> = self
            .devices
            .iter()
            .filter(|(_, stream)| !stream.screen)
            .map(|(device, _)| *device)
            .collect();
        self.tell_run(&off, run);
        self.ask_all(false)
    }

    /// Output the session made, coalesced into updates for every device that
    /// follows ([`COALESCE`]). A device whose queue overflows, or whose
    /// update can't be made, starts over from a snapshot: the requester ids
    /// to ask for.
    pub fn output(&mut self, bytes: &[u8]) -> Vec<RequesterId> {
        self.output_at(bytes, Instant::now())
    }

    /// [`Self::output`] at `now`.
    pub fn output_at(&mut self, bytes: &[u8], now: Instant) -> Vec<RequesterId> {
        let idle = self.pending.is_empty() && !self.following();
        let Some(seq) = self.seq.as_mut() else {
            return Vec::new();
        };
        if idle {
            // Nobody to send it to: numbered, so a snapshot counts it.
            seq.next_update();
            return Vec::new();
        }
        self.pending.extend_from_slice(bytes);
        if self.pending.len() >= FLUSH_AT || self.due(now) {
            self.flush(now)
        } else {
            Vec::new()
        }
    }

    /// Whether some device takes updates now.
    fn following(&self) -> bool {
        self.devices
            .values()
            .any(|d| d.screen && d.awaiting.is_none())
    }

    /// When waiting output is to go; `None` with none waiting.
    fn deadline(&self) -> Option<Instant> {
        if self.pending.is_empty() {
            return None;
        }
        Some(
            self.flushed_at
                .map_or_else(Instant::now, |at| at + self.coalesce),
        )
    }

    fn due(&self, now: Instant) -> bool {
        self.flushed_at.is_none_or(|at| now >= at + self.coalesce)
    }

    /// Send waiting output whose time has come: `None` when none went, else
    /// the requester ids to ask for (as [`Self::output`]).
    pub fn flush_due(&mut self, now: Instant) -> Option<Vec<RequesterId>> {
        (!self.pending.is_empty() && self.due(now)).then(|| self.flush(now))
    }

    /// Send what output is waiting as one update now: before anything that
    /// stamps a `seq` (a snapshot's, a dialog's), so it counts that output.
    fn flush(&mut self, now: Instant) -> Vec<RequesterId> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let bytes = std::mem::take(&mut self.pending);
        self.flushed_at = Some(now);
        self.send_update(&bytes)
    }

    /// `bytes` as one update for every device that follows: compressed
    /// once for every device taking frames, and through its own stream for
    /// each taking them streamed.
    fn send_update(&mut self, bytes: &[u8]) -> Vec<RequesterId> {
        let Some(seq) = self.seq.as_mut() else {
            return Vec::new();
        };
        let number = seq.next_update();
        let run = seq.run();
        if !self.following() {
            return Vec::new();
        }
        let update = |packed| {
            encode(&ToDevice::Update {
                run,
                seq: number,
                bytes: packed,
            })
            .ok()
        };
        let mut framed = None;
        let mut overflowed = Vec::new();
        for (device, stream) in &mut self.devices {
            if !stream.screen || stream.awaiting.is_some() {
                continue;
            }
            stream.sent_seq = Some(number);
            let frame = if stream.streamed {
                stream
                    .packer
                    .as_mut()
                    .and_then(|packer| packer.pack(bytes).ok())
                    .and_then(update)
            } else {
                framed
                    .get_or_insert_with(|| {
                        self.packer.pack(Kind::Update, bytes).ok().and_then(update)
                    })
                    .clone()
            };
            // Not made: the device starts over from a snapshot.
            let Some(frame) = frame else {
                overflowed.push(*device);
                continue;
            };
            if let Some(held) = stream.held.as_mut() {
                // Waits for its snapshot; too much of it, and the device
                // starts over from a fresh one instead.
                held.bytes += frame.len();
                held.frames.push(frame.clone());
                if held.bytes > self.limit {
                    overflowed.push(*device);
                }
                continue;
            }
            stream.queue.push(frame.clone());
            if stream.queue.is_skipping() {
                overflowed.push(*device);
            }
        }
        // Asked for now, not when the device's writer pops the skip: a slow
        // device's writer is stuck in a network write. A fresh queue, so the
        // snapshot isn't dropped behind a skip the writer hasn't seen.
        overflowed
            .iter()
            .filter_map(|device| {
                if let Some(stream) = self.devices.get_mut(device) {
                    stream.queue = SessionQueue::new(self.limit);
                    stream.dropped = true;
                }
                self.ask(device, true)
            })
            .collect()
    }

    /// The daemon skipped ahead for the window, dropping output every device
    /// would have seen: each starts over from a snapshot, marked skipped.
    pub fn screen(&mut self) -> Vec<RequesterId> {
        self.ask_all(true)
    }

    /// The session's terminal changed size: each device starts over from a
    /// snapshot, which carries the new size. Nothing was dropped.
    pub fn resized(&mut self) -> Vec<RequesterId> {
        self.ask_all(false)
    }

    /// The daemon's [Dialog generation] moved: the `seq` a dialog appeared or
    /// changed at, for the input check; `None` when it didn't move. The dialog
    /// frame follows the output that drew it, so that is the last update.
    ///
    /// Output waiting to be coalesced goes first, so the stamp counts it;
    /// the requester ids that sending asks for go in `asks`.
    pub fn dialog(&mut self, generation: u64, asks: &mut Vec<RequesterId>) -> Option<u64> {
        if self.dialog_generation == Some(generation) {
            return None;
        }
        self.dialog_generation = Some(generation);
        asks.extend(self.flush(Instant::now()));
        let seq = self.seq.as_mut()?;
        seq.dialog_changed();
        seq.dialog_changed_at()
    }

    /// Part of the daemon's snapshot for requester `id`.
    pub fn snapshot_part(&mut self, id: RequesterId, bytes: &[u8]) {
        if let Some(awaiting) = self.awaiting_mut(id) {
            awaiting.bytes.extend_from_slice(bytes);
        }
    }

    fn awaiting_mut(&mut self, id: RequesterId) -> Option<&mut Awaiting> {
        self.devices
            .values_mut()
            .filter_map(|stream| stream.awaiting.as_mut())
            .find(|awaiting| awaiting.requester == id)
    }

    /// The end of the snapshot for requester `id`, taken at the session's
    /// `size` (columns, rows): to be packed, after which its device follows.
    /// Updates made meanwhile wait for it ([`Self::snapshot_packed`]).
    ///
    /// The snapshot shows every output before it: what waits to be
    /// coalesced goes first, so its `seq` counts that output; the requester
    /// ids sending it asks for go in `asks`.
    pub fn snapshot_end(
        &mut self,
        id: RequesterId,
        size: (u16, u16),
        asks: &mut Vec<RequesterId>,
    ) -> Option<SnapshotToPack> {
        self.awaiting_mut(id)?;
        asks.extend(self.flush(Instant::now()));
        let seq = self.seq.as_ref()?;
        let (run, at) = (seq.run(), seq.snapshot_seq());
        let (device, awaiting) = self.devices.iter_mut().find_map(|(device, stream)| {
            let awaiting = stream
                .awaiting
                .take_if(|awaiting| awaiting.requester == id)?;
            if stream.streamed {
                // Its stream starts again with this snapshot, the updates
                // held behind it included. Not made, the first of them
                // starts the device over.
                stream.packer = StreamPacker::new().ok();
            }
            stream.held = Some(Held {
                requester: id,
                frames: Vec::new(),
                bytes: 0,
            });
            Some((*device, awaiting))
        })?;
        Some(SnapshotToPack {
            device,
            requester: id,
            head: SnapshotHead {
                run,
                seq: at,
                cols: size.0,
                rows: size.1,
                skipped: awaiting.skipped,
            },
            bytes: awaiting.bytes,
        })
    }

    /// `snapshot`, packed (`None`: it couldn't be): queued for its device,
    /// then the updates made while it was packed. One for a run, or a wait,
    /// that has since been replaced is dropped. An unusable one is asked for
    /// again: the requester id.
    pub fn snapshot_packed(
        &mut self,
        snapshot: &SnapshotToPack,
        frames: Option<Vec<Vec<u8>>>,
    ) -> Option<RequesterId> {
        let current = self.seq.as_ref().map(ScreenSeq::run);
        let stream = self.devices.get_mut(&snapshot.device)?;
        if current != Some(snapshot.head.run) {
            return None;
        }
        let held = stream
            .held
            .take_if(|held| held.requester == snapshot.requester)?;
        let Some(frames) = frames else {
            // Not packed (too many waiting, say): its held updates are gone,
            // and it is asked for again through the device's gate. Denied,
            // the device sees the gap in what follows and asks itself.
            if !stream.resync.allow(Instant::now()) {
                return None;
            }
            return self.ask(&snapshot.device, true);
        };
        for frame in frames.into_iter().chain(held.frames) {
            stream.queue.push(frame);
        }
        // Held updates came after the snapshot: the newest of both.
        stream.sent_seq = stream.sent_seq.max(Some(snapshot.head.seq));
        None
    }

    /// The newest update `seq` given to `device` in this run; `None` before
    /// any. A write's `seen_seq` is held to it: a device can't have drawn
    /// what it was never sent.
    #[must_use]
    pub fn sent_seq(&self, device: &EndpointId) -> Option<u64> {
        self.devices.get(device).and_then(|stream| stream.sent_seq)
    }

    /// A device opened this session: the requester id to ask for its
    /// snapshot; `None` before the daemon named its run (it can't answer).
    /// `streamed`: it takes its updates streamed
    /// ([`crate::compress::streams_updates`]).
    pub fn open(&mut self, device: EndpointId, streamed: bool) -> Option<RequesterId> {
        self.seq.as_ref()?;
        self.insert(device, true, streamed);
        self.ask(&device, false)
    }

    /// A device opened this session to read its entries only: open (an
    /// onlooker), with no screen until it turns it on.
    pub fn open_without_screen(&mut self, device: EndpointId, streamed: bool) {
        self.insert(device, false, streamed);
        if let Some(run) = self.seq.as_ref().map(ScreenSeq::run) {
            self.tell_run(&[device], run);
        }
    }

    /// Tell `devices` (their screens off) the session's run, so they can
    /// write to Claude from its entries (spec §6). Best effort: a queue that
    /// can't take it starts over, and the next run or reopen tells it again.
    fn tell_run(&mut self, devices: &[EndpointId], run: u64) {
        let Ok(frame) = encode(&ToDevice::Run { run }) else {
            return;
        };
        for device in devices {
            let Some(stream) = self.devices.get_mut(device) else {
                continue;
            };
            stream.queue.push(frame.clone());
            if stream.queue.is_skipping() {
                self.start_queue_over(device);
            }
        }
    }

    /// `device`'s queue overflowed: a fresh one, its entries start over
    /// ([`Self::dropped`]), and with its screen off it is told the run again
    /// first, since that went with the queue.
    fn start_queue_over(&mut self, device: &EndpointId) {
        let run = self.seq.as_ref().map(ScreenSeq::run);
        let Some(stream) = self.devices.get_mut(device) else {
            return;
        };
        stream.queue = SessionQueue::new(self.limit);
        stream.dropped = true;
        if let (false, Some(run)) = (stream.screen, run) {
            if let Ok(frame) = encode(&ToDevice::Run { run }) {
                stream.queue.push(frame);
            }
        }
    }

    /// Turn `device`'s screen on: the requester id to ask for its snapshot,
    /// asked again if it was on (a new screen needs the whole of it); `None`
    /// before the daemon named its run, whose hello then asks for it. Or
    /// off: no more updates, what was queued dropped (its entries start over
    /// if any went, [`Self::dropped`]) and a snapshot under way with it.
    pub fn set_screen(&mut self, device: &EndpointId, on: bool) -> Option<RequesterId> {
        self.set_screen_at(device, on, Instant::now())
    }

    /// [`Self::set_screen`] at `now`. Turned on (again, or anew), its
    /// snapshot is asked for through the same gate as a `Resync`: a device
    /// flipping its screen gets at most one a second, and one it was denied
    /// comes when it asks again (its screen re-asks on a timer).
    pub fn set_screen_at(
        &mut self,
        device: &EndpointId,
        on: bool,
        now: Instant,
    ) -> Option<RequesterId> {
        let stream = self.devices.get_mut(device)?;
        let was = std::mem::replace(&mut stream.screen, on);
        if on {
            self.seq.as_ref()?;
            let stream = self.devices.get_mut(device)?;
            if !stream.resync.allow(now) {
                return None;
            }
            return self.ask(device, false);
        }
        if was {
            stream.awaiting = None;
            stream.held = None;
            // Its entries start over only if some went with the queue.
            if !stream.queue.is_empty() {
                stream.queue = SessionQueue::new(self.limit);
                stream.dropped = true;
            }
            // The snapshot that names the run may be what just went: told
            // the run, it can still write from its entries.
            if let Some(run) = self.seq.as_ref().map(ScreenSeq::run) {
                self.tell_run(&[*device], run);
            }
        }
        None
    }

    fn insert(&mut self, device: EndpointId, screen: bool, streamed: bool) {
        self.devices.insert(
            device,
            DeviceStream {
                queue: SessionQueue::new(self.limit),
                resync: ResyncGate::default(),
                awaiting: None,
                held: None,
                dropped: false,
                screen,
                sent_seq: None,
                streamed,
                packer: None,
            },
        );
    }

    /// A device asked to resync: a requester id to ask for, at most once a
    /// second per device ([`ResyncGate`]).
    pub fn resync(&mut self, device: &EndpointId, now: Instant) -> Option<RequesterId> {
        let stream = self.devices.get_mut(device)?;
        // Screen off: nothing to ask for, and the gate is kept for later.
        if !stream.screen {
            return None;
        }
        let allowed = stream.resync.allow(now);
        if allowed {
            self.ask(device, false)
        } else {
            None
        }
    }

    /// The device closed the session, or went away.
    pub fn close(&mut self, device: &EndpointId) {
        self.devices.remove(device);
    }

    /// Whether `device` has this session open.
    #[must_use]
    pub fn is_open(&self, device: &EndpointId) -> bool {
        self.devices.contains_key(device)
    }

    /// How many devices have the session open.
    #[must_use]
    pub fn open_count(&self) -> usize {
        self.devices.len()
    }

    /// The next thing to write to `device`'s stream. A queue that skipped
    /// ahead starts its device over from a snapshot, marked skipped. With
    /// output waiting to be coalesced that it would get, when to look again.
    pub fn pop(&mut self, device: &EndpointId) -> Pop {
        let deadline = self.deadline();
        let Some(stream) = self.devices.get_mut(device) else {
            return Pop::Empty;
        };
        match stream.queue.pop() {
            Next::Frame(bytes) => Pop::Frame(bytes),
            Next::Empty => match deadline {
                Some(at) if stream.screen && stream.awaiting.is_none() => Pop::Wait(at),
                _ => Pop::Empty,
            },
            Next::SkipAhead => {
                stream.dropped = true;
                self.ask(device, true).map_or(Pop::Empty, Pop::Ask)
            }
        }
    }

    /// Queue `frame`, an encoded message for `device` alone (readable-view
    /// entries), behind what is queued for it.
    ///
    /// # Errors
    /// Too much for its queue: the queue is dropped, and the device starts
    /// over, from a fresh snapshot when its screen is on (the requester id to
    /// ask for it).
    pub fn send(&mut self, device: &EndpointId, frame: Vec<u8>) -> Result<(), Option<RequesterId>> {
        let Some(stream) = self.devices.get_mut(device) else {
            return Ok(());
        };
        stream.queue.push(frame);
        if !stream.queue.is_skipping() {
            return Ok(());
        }
        self.start_queue_over(device);
        Err(self.ask(device, true))
    }

    /// Whether nothing is queued for `device` (or it isn't open): room for a
    /// big message sent a part at a time.
    #[must_use]
    pub fn idle(&self, device: &EndpointId) -> bool {
        self.devices
            .get(device)
            .is_none_or(|stream| stream.queue.is_empty())
    }

    /// Whether `device`'s queue was dropped since this last said so.
    pub fn dropped(&mut self, device: &EndpointId) -> bool {
        self.devices
            .get_mut(device)
            .is_some_and(|stream| std::mem::take(&mut stream.dropped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{Decoded, Decoder};
    use crate::compress::decompress;

    const A: EndpointId = [1; 32];
    const B: EndpointId = [2; 32];
    const C: EndpointId = [3; 32];
    const SIZE: (u16, u16) = (80, 24);
    const MS: Duration = Duration::from_millis(1);

    /// A fan-out that sends every chunk as its own update.
    fn every_chunk(limit: usize) -> SessionFanout {
        SessionFanout::new(limit)
            .expect("fanout")
            .with_coalesce(Duration::ZERO)
    }

    /// A fan-out coalescing as the host's does, `A` following it.
    fn coalescing() -> SessionFanout {
        let mut fanout = SessionFanout::new(1 << 20).expect("fanout");
        fanout.hello(7);
        following(&mut fanout, A, b"screen");
        drain(&mut fanout, &A);
        fanout
    }

    fn updates(messages: &[ToDevice]) -> Vec<(u64, String)> {
        messages.iter().filter_map(update_text).collect()
    }

    #[test]
    fn output_after_a_quiet_spell_goes_at_once_and_a_burst_goes_as_one_update() {
        let mut fanout = coalescing();
        let t0 = Instant::now();
        fanout.output_at(b"a", t0);
        assert_eq!(updates(&drain(&mut fanout, &A).0), [(1, "a".into())]);
        fanout.output_at(b"b", t0 + 10 * MS);
        fanout.output_at(b"c", t0 + 20 * MS);
        assert_eq!(fanout.pop(&A), Pop::Wait(t0 + COALESCE));
        assert_eq!(fanout.flush_due(t0 + 30 * MS), None, "not yet");
        assert_eq!(fanout.flush_due(t0 + COALESCE), Some(Vec::new()));
        assert_eq!(updates(&drain(&mut fanout, &A).0), [(2, "bc".into())]);
        assert_eq!(fanout.flush_due(t0 + 200 * MS), None, "nothing waits");
    }

    #[test]
    fn waiting_output_reaching_the_limit_goes_at_once() {
        let mut fanout = coalescing();
        let t0 = Instant::now();
        fanout.output_at(b"a", t0);
        fanout.output_at(&vec![b'x'; FLUSH_AT], t0 + MS);
        let (messages, _) = drain(&mut fanout, &A);
        assert_eq!(updates(&messages).len(), 2, "{messages:?}");
    }

    #[test]
    fn a_dialog_is_stamped_with_the_waiting_output_that_drew_it() {
        let mut fanout = coalescing();
        let t0 = Instant::now();
        fanout.output_at(b"one", t0);
        fanout.output_at(b"the dialog", t0 + MS);
        assert_eq!(fanout.dialog(4, &mut Vec::new()), Some(2));
        assert_eq!(
            updates(&drain(&mut fanout, &A).0),
            [(1, "one".into()), (2, "the dialog".into())]
        );
    }

    #[test]
    fn a_snapshot_counts_the_output_waiting_before_it() {
        let mut fanout = coalescing();
        let t0 = Instant::now();
        fanout.output_at(b"one", t0);
        let id = fanout.open(B, false).expect("asks");
        fanout.output_at(b"two", t0 + MS);
        assert_eq!(fanout.pop(&B), Pop::Empty, "B waits for its snapshot");
        let to_pack = fanout
            .snapshot_end(id, SIZE, &mut Vec::new())
            .expect("to pack");
        assert_eq!(to_pack.head.seq, 2, "the snapshot shows \"two\"");
        assert_eq!(
            updates(&drain(&mut fanout, &A).0),
            [(1, "one".into()), (2, "two".into())]
        );
    }

    #[test]
    fn a_new_run_drops_the_old_runs_waiting_output() {
        let mut fanout = coalescing();
        let t0 = Instant::now();
        fanout.output_at(b"one", t0);
        fanout.output_at(b"old run", t0 + MS);
        fanout.hello(8);
        assert_eq!(fanout.flush_due(t0 + COALESCE), None);
    }

    /// Every message waiting for `device`, the asks it would make included.
    fn drain(fanout: &mut SessionFanout, device: &EndpointId) -> (Vec<ToDevice>, Vec<RequesterId>) {
        let mut decoder = Decoder::<ToDevice>::new();
        let mut asks = Vec::new();
        loop {
            match fanout.pop(device) {
                Pop::Frame(bytes) => decoder.push(&bytes),
                Pop::Ask(id) => asks.push(id),
                Pop::Empty | Pop::Wait(_) => break,
            }
        }
        let mut messages = Vec::new();
        while let Ok(Some(Decoded::Message(message))) = decoder.next_message() {
            messages.push(message);
        }
        (messages, asks)
    }

    fn update_text(message: &ToDevice) -> Option<(u64, String)> {
        match message {
            ToDevice::Update { seq, bytes, .. } => Some((
                *seq,
                String::from_utf8(decompress(Kind::Update, bytes).expect("update")).expect("utf8"),
            )),
            _ => None,
        }
    }

    fn pack(snapshot: &SnapshotToPack) -> Option<Vec<Vec<u8>>> {
        pack_snapshot(&mut Packer::new().expect("packer"), snapshot)
    }

    /// The end of snapshot `id`, packed and queued as the host does it.
    fn finish(fanout: &mut SessionFanout, id: RequesterId) -> Option<RequesterId> {
        let to_pack = fanout.snapshot_end(id, SIZE, &mut Vec::new())?;
        let frames = pack(&to_pack);
        fanout.snapshot_packed(&to_pack, frames)
    }

    /// A device opened and given its snapshot showing `screen`.
    fn following(fanout: &mut SessionFanout, device: EndpointId, screen: &[u8]) {
        let id = fanout.open(device, false).expect("asks");
        fanout.snapshot_part(id, screen);
        finish(fanout, id);
    }

    #[test]
    fn updates_made_while_a_snapshot_is_packed_follow_it_in_order() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(7);
        let id = fanout.open(A, false).expect("asks");
        fanout.snapshot_part(id, b"screen");
        let Some(to_pack) = fanout.snapshot_end(id, SIZE, &mut Vec::new()) else {
            panic!("a snapshot to pack");
        };
        // Packed elsewhere, meanwhile output goes on.
        fanout.output(b"during");
        let frames = pack(&to_pack);
        assert_eq!(fanout.snapshot_packed(&to_pack, frames), None);
        fanout.output(b"after");
        let (messages, _) = drain(&mut fanout, &A);
        assert!(
            matches!(messages[0], ToDevice::Snapshot { .. }),
            "{messages:?}"
        );
        let updates: Vec<String> = messages
            .iter()
            .filter_map(update_text)
            .map(|(_, text)| text)
            .collect();
        assert_eq!(updates, vec!["during".to_string(), "after".to_string()]);
    }

    /// Snapshots that can't be packed again and again (the packing queue
    /// full) are asked for at most once a second, and the device isn't left
    /// waiting on one: what follows reaches it, and its gap asks again.
    #[test]
    fn a_snapshot_not_packed_again_and_again_is_asked_for_once_a_second() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(7);
        let id = fanout.open(A, false).expect("asks");
        let to_pack = fanout
            .snapshot_end(id, SIZE, &mut Vec::new())
            .expect("a snapshot");
        let again = fanout.snapshot_packed(&to_pack, None).expect("asked again");
        let to_pack = fanout
            .snapshot_end(again, SIZE, &mut Vec::new())
            .expect("a snapshot");
        assert_eq!(
            fanout.snapshot_packed(&to_pack, None),
            None,
            "not within the second"
        );
        fanout.output(b"after");
        let (messages, _) = drain(&mut fanout, &A);
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, ToDevice::Update { .. })),
            "{messages:?}"
        );
    }

    #[test]
    fn a_snapshot_that_couldnt_be_packed_or_came_too_late_is_asked_again_or_dropped() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(7);
        let id = fanout.open(A, false).expect("asks");
        let Some(to_pack) = fanout.snapshot_end(id, SIZE, &mut Vec::new()) else {
            panic!("a snapshot to pack");
        };
        assert!(
            fanout.snapshot_packed(&to_pack, None).is_some(),
            "asked again"
        );
        // A new run meanwhile: a pack for the old one is dropped.
        let id = fanout.open(B, false).expect("asks");
        let Some(old) = fanout.snapshot_end(id, SIZE, &mut Vec::new()) else {
            panic!("a snapshot to pack");
        };
        fanout.hello(8);
        let frames = pack(&old);
        assert_eq!(fanout.snapshot_packed(&old, frames), None);
        let (messages, _) = drain(&mut fanout, &B);
        assert!(messages.is_empty(), "{messages:?}");
    }

    #[test]
    fn a_slow_pack_of_a_snapshot_since_asked_again_never_takes_the_new_ones_place() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(7);
        let first = fanout.open(A, false).expect("asks");
        let old = fanout
            .snapshot_end(first, SIZE, &mut Vec::new())
            .expect("to pack");
        let again = fanout.resync(&A, Instant::now()).expect("asks again");
        let new = fanout
            .snapshot_end(again, SIZE, &mut Vec::new())
            .expect("to pack");
        fanout.output(b"after");
        // The old pack finishes first: dropped, the new one still waits.
        let frames = pack(&old);
        assert_eq!(fanout.snapshot_packed(&old, frames), None);
        assert_eq!(drain(&mut fanout, &A).0, Vec::new());
        let frames = pack(&new);
        assert_eq!(fanout.snapshot_packed(&new, frames), None);
        let (messages, _) = drain(&mut fanout, &A);
        let snapshots = messages
            .iter()
            .filter(|message| matches!(message, ToDevice::Snapshot { .. }))
            .count();
        assert_eq!(snapshots, 1, "{messages:?}");
        let updates: Vec<String> = messages
            .iter()
            .filter_map(update_text)
            .map(|(_, t)| t)
            .collect();
        assert_eq!(updates, vec!["after".to_string()]);
    }

    #[test]
    fn a_message_for_one_device_goes_in_its_queue_and_a_dropped_queue_is_told() {
        let mut fanout = every_chunk(1024);
        fanout.hello(7);
        following(&mut fanout, A, b"x");
        following(&mut fanout, B, b"x");
        drain(&mut fanout, &A);
        drain(&mut fanout, &B);
        let note = encode(&ToDevice::Refused {
            reason: crate::message::RefuseReason::Stale,
        })
        .expect("encodes");
        assert_eq!(fanout.send(&A, note.clone()), Ok(()));
        assert!(!fanout.dropped(&A));
        let (messages, _) = drain(&mut fanout, &A);
        assert_eq!(messages.len(), 1);
        assert_eq!(drain(&mut fanout, &B).0, Vec::new(), "only A's");
        // Too much for its queue: it starts over from a snapshot, and the
        // caller hears that what it queued was dropped, once.
        let big = vec![0; 4096];
        assert!(
            matches!(fanout.send(&A, big), Err(Some(_))),
            "a fresh snapshot is asked for"
        );
        assert!(fanout.dropped(&A));
        assert!(!fanout.dropped(&A));
        // Output overflowing its queue drops what was queued too.
        let noise: Vec<u8> = (0..16_384_u32)
            .map(|n| (n.wrapping_mul(2_654_435_761) >> 24).to_le_bytes()[0])
            .collect();
        fanout.output(&noise);
        assert!(fanout.dropped(&B));
    }

    #[test]
    fn a_device_with_its_screen_off_gets_no_screen_until_it_turns_it_on() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(7);
        fanout.open_without_screen(A, false);
        assert!(fanout.is_open(&A), "still open: an onlooker");
        fanout.output(b"unseen");
        // No screen, but its run, for writing to Claude from its entries.
        assert_eq!(drain(&mut fanout, &A).0, vec![ToDevice::Run { run: 7 }]);
        // A new run asks every device for a screen, but not this one: it is
        // told the new run.
        assert_eq!(fanout.hello(8), Vec::<RequesterId>::new());
        assert_eq!(drain(&mut fanout, &A).0, vec![ToDevice::Run { run: 8 }]);
        // On: a snapshot, then updates.
        let id = fanout.set_screen(&A, true).expect("asks");
        fanout.snapshot_part(id, b"screen");
        finish(&mut fanout, id);
        fanout.output(b"seen");
        let (messages, _) = drain(&mut fanout, &A);
        assert!(
            matches!(messages[0], ToDevice::Snapshot { .. }),
            "{messages:?}"
        );
        assert_eq!(messages.len(), 2);
        // Off again: updates stop, and a snapshot asked for is dropped; the
        // run is told again.
        fanout.set_screen(&A, false);
        fanout.output(b"unseen again");
        assert_eq!(drain(&mut fanout, &A).0, vec![ToDevice::Run { run: 8 }]);
        assert_eq!(fanout.resync(&A, Instant::now()), None);
    }

    /// What each device was given, for holding its `seen_seq` to it.
    #[test]
    fn the_newest_update_given_each_device_is_known() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(7);
        assert_eq!(fanout.sent_seq(&A), None, "not open");
        following(&mut fanout, A, b"x");
        let after_snapshot = fanout.sent_seq(&A).expect("its snapshot's");
        fanout.output(b"one");
        fanout.output(b"two");
        assert_eq!(fanout.sent_seq(&A), Some(after_snapshot + 2));
        // A new run starts the count again.
        fanout.hello(8);
        assert_eq!(fanout.sent_seq(&A), None);
    }

    #[test]
    fn a_screen_off_stream_opened_before_the_run_is_named_hears_it_once_it_is() {
        let mut fanout = every_chunk(1 << 20);
        fanout.open_without_screen(A, false);
        assert_eq!(drain(&mut fanout, &A).0, Vec::new());
        fanout.hello(3);
        assert_eq!(drain(&mut fanout, &A).0, vec![ToDevice::Run { run: 3 }]);
        // The same run said again: nothing new.
        fanout.hello(3);
        assert_eq!(drain(&mut fanout, &A).0, Vec::new());
    }

    #[test]
    fn turning_the_screen_off_drops_what_was_queued_and_on_again_asks_afresh() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(7);
        following(&mut fanout, A, b"x");
        fanout.output(b"queued");
        fanout.set_screen(&A, false);
        // Nothing stale, but the run: the snapshot that would have named it
        // may be what was dropped, and the device writes from its entries.
        assert_eq!(drain(&mut fanout, &A).0, vec![ToDevice::Run { run: 7 }]);
        assert!(fanout.dropped(&A), "its entries start over too");
        // Off and on again with nothing queued: entries are left alone.
        assert!(fanout.set_screen(&A, true).is_some());
        fanout.set_screen(&A, false);
        assert!(!fanout.dropped(&A));
        // A resync while off doesn't use up the gate.
        assert_eq!(fanout.resync(&A, Instant::now()), None);
    }

    /// A screen turned on asks for a snapshot through the resync gate: a
    /// device flipping it on and off, or on and on, asks once a second.
    #[test]
    fn turning_the_screen_on_again_and_again_asks_once_a_second() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(7);
        fanout.open_without_screen(A, false);
        let t = Instant::now();
        assert!(fanout.set_screen_at(&A, true, t).is_some(), "the first");
        let mut asked = 0;
        for _ in 0..20 {
            fanout.set_screen_at(&A, false, t);
            asked += usize::from(fanout.set_screen_at(&A, true, t).is_some());
            asked += usize::from(fanout.set_screen_at(&A, true, t).is_some());
        }
        assert_eq!(asked, 0, "no more within the second");
        let later = t + std::time::Duration::from_secs(1);
        assert!(
            fanout.set_screen_at(&A, true, later).is_some(),
            "a new screen, a second on"
        );
    }

    #[test]
    fn a_screen_turned_on_before_the_daemon_names_its_run_comes_with_its_hello() {
        let mut fanout = every_chunk(1024);
        fanout.open_without_screen(A, false);
        assert_eq!(fanout.set_screen(&A, true), None);
        assert_eq!(fanout.hello(7).len(), 1, "its snapshot asked for then");
    }

    #[test]
    fn a_message_too_big_for_a_screen_off_queue_is_told_as_dropped() {
        let mut fanout = every_chunk(1024);
        fanout.hello(7);
        fanout.open_without_screen(A, false);
        assert_eq!(drain(&mut fanout, &A).0, vec![ToDevice::Run { run: 7 }]);
        assert_eq!(fanout.send(&A, vec![0; 16]), Ok(()));
        assert_eq!(
            fanout.send(&A, vec![0; 4096]),
            Err(None),
            "dropped, no snapshot"
        );
        // The run it was told went with the queue: told again, first.
        assert_eq!(drain(&mut fanout, &A).0, vec![ToDevice::Run { run: 7 }]);
    }

    #[test]
    fn too_much_output_while_a_snapshot_is_packed_starts_the_device_over() {
        let mut fanout = every_chunk(64);
        fanout.hello(7);
        let id = fanout.open(A, false).expect("asks");
        let Some(_) = fanout.snapshot_end(id, SIZE, &mut Vec::new()) else {
            panic!("a snapshot to pack");
        };
        let noise: Vec<u8> = (0..4096_u32)
            .map(|n| (n.wrapping_mul(2_654_435_761) >> 24).to_le_bytes()[0])
            .collect();
        assert_eq!(
            fanout.output(&noise).len(),
            1,
            "a fresh snapshot is asked for"
        );
    }

    #[test]
    fn an_opened_session_starts_from_its_snapshot_then_follows_updates() {
        let mut fanout = every_chunk(1 << 20);
        assert_eq!(
            fanout.open(A, false),
            None,
            "no run named yet: the daemon can't answer"
        );
        fanout.hello(7);
        fanout.output(b"before anyone looked");
        let id = fanout.open(A, false).expect("asks");
        fanout.output(b"while the snapshot is made");
        fanout.snapshot_part(id, b"the ");
        fanout.snapshot_part(id, b"screen");
        finish(&mut fanout, id);
        fanout.output(b"after");
        let (messages, asks) = drain(&mut fanout, &A);
        assert_eq!(asks, Vec::<RequesterId>::new());
        let ToDevice::Snapshot {
            run,
            seq,
            cols,
            rows,
            bytes,
            skipped,
        } = &messages[0]
        else {
            panic!("a snapshot first: {messages:?}")
        };
        assert_eq!((*run, *seq, *cols, *rows, *skipped), (7, 2, 80, 24, false));
        assert_eq!(
            decompress(Kind::Snapshot, bytes).expect("snapshot"),
            b"the screen"
        );
        assert_eq!(
            messages[1..]
                .iter()
                .filter_map(update_text)
                .collect::<Vec<_>>(),
            [(3, "after".to_string())],
            "only what the snapshot doesn't show"
        );
    }

    /// A device's screen as it would draw what reached it: `(screens,
    /// output since the last screen, resyncs asked)`.
    fn drawn(
        fanout: &mut SessionFanout,
        device: &EndpointId,
        screen: &mut crate::device_view::SessionScreen,
    ) -> (usize, String, usize) {
        use crate::device_view::ScreenEvent;
        let (messages, _) = drain(fanout, device);
        let (mut screens, mut output, mut resyncs) = (0, Vec::new(), 0);
        for message in messages {
            for event in screen.on_message(message, Instant::now()) {
                match event {
                    ScreenEvent::Screen { .. } => {
                        screens += 1;
                        output.clear();
                    }
                    ScreenEvent::Output(bytes) => output.extend(bytes),
                    ScreenEvent::Resync => resyncs += 1,
                    _ => {}
                }
            }
        }
        (screens, String::from_utf8(output).expect("utf8"), resyncs)
    }

    fn streamed_screen() -> crate::device_view::SessionScreen {
        crate::device_view::SessionScreen::for_host(crate::compress::STREAMED_UPDATES_MINOR)
            .expect("screen")
    }

    /// Open `device` with its updates streamed and give it its snapshot.
    fn following_streamed(fanout: &mut SessionFanout, device: EndpointId) {
        let id = fanout.open(device, true).expect("asks");
        finish(fanout, id);
    }

    #[test]
    fn streamed_updates_follow_each_snapshot_held_ones_and_resyncs_included() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        let mut screen = streamed_screen();
        following_streamed(&mut fanout, A);
        fanout.output(b"one ");
        fanout.output(b"two");
        assert_eq!(
            drawn(&mut fanout, &A, &mut screen),
            (1, "one two".into(), 0)
        );
        // A resync: updates queued before it, one made while its snapshot
        // is packed, then more; all drawn from the stream started anew.
        fanout.output(b"before ");
        let again = fanout.resync(&A, Instant::now()).expect("asks");
        let to_pack = fanout
            .snapshot_end(again, SIZE, &mut Vec::new())
            .expect("to pack");
        fanout.output(b"held ");
        let frames = pack(&to_pack);
        fanout.snapshot_packed(&to_pack, frames);
        fanout.output(b"after");
        assert_eq!(
            drawn(&mut fanout, &A, &mut screen),
            (1, "held after".into(), 0)
        );
    }

    #[test]
    fn a_streamed_device_that_skipped_ahead_follows_its_fresh_stream() {
        let mut fanout = every_chunk(4096);
        fanout.hello(1);
        let mut screen = streamed_screen();
        following_streamed(&mut fanout, A);
        fanout.output(b"seen");
        assert_eq!(drawn(&mut fanout, &A, &mut screen), (1, "seen".into(), 0));
        let mut asks = Vec::new();
        for i in 0..200 {
            asks.extend(fanout.output(format!("{i:03}{}", "x".repeat(64)).as_bytes()));
        }
        assert_eq!(asks.len(), 1, "it starts over once");
        finish(&mut fanout, asks[0]);
        fanout.output(b"next");
        let (screens, output, resyncs) = drawn(&mut fanout, &A, &mut screen);
        assert_eq!((screens, resyncs), (1, 0));
        assert!(output.ends_with("next"), "{output}");
    }

    #[test]
    fn streamed_and_framed_devices_and_a_late_joiner_each_draw_every_update() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        let (mut a, mut b, mut c) = (
            streamed_screen(),
            streamed_screen(),
            crate::device_view::SessionScreen::new().expect("screen"),
        );
        following_streamed(&mut fanout, A);
        following(&mut fanout, C, b"");
        fanout.output(b"early ");
        following_streamed(&mut fanout, B);
        fanout.output(b"late");
        assert_eq!(drawn(&mut fanout, &A, &mut a), (1, "early late".into(), 0));
        assert_eq!(drawn(&mut fanout, &B, &mut b), (1, "late".into(), 0));
        assert_eq!(drawn(&mut fanout, &C, &mut c), (1, "early late".into(), 0));
    }

    #[test]
    fn a_slow_device_skips_ahead_alone() {
        let mut fanout = every_chunk(4096);
        fanout.hello(1);
        following(&mut fanout, A, b"a");
        following(&mut fanout, B, b"b");
        let (_, _) = drain(&mut fanout, &A);
        let mut fast_got = 0;
        let mut asks = Vec::new();
        for i in 0..200 {
            asks.extend(fanout.output(format!("chunk {i:03} {}", "x".repeat(64)).as_bytes()));
            // A keeps up; B is never read.
            fast_got += drain(&mut fanout, &A)
                .0
                .iter()
                .filter_map(update_text)
                .count();
        }
        assert_eq!(fast_got, 200, "the fast device gets every update");
        assert_eq!(asks.len(), 1, "the slow one is asked a fresh snapshot for");
        fanout.snapshot_part(asks[0], b"now");
        finish(&mut fanout, asks[0]);
        let (messages, _) = drain(&mut fanout, &B);
        assert!(
            matches!(
                messages.last(),
                Some(ToDevice::Snapshot {
                    skipped: true,
                    seq: 200,
                    ..
                })
            ),
            "{messages:?}"
        );
    }

    #[test]
    fn a_new_run_starts_every_device_over() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        following(&mut fanout, A, b"a");
        fanout.output(b"x");
        let asks = fanout.hello(2);
        assert_eq!(asks.len(), 1);
        fanout.output(b"dropped: the snapshot will show it");
        fanout.snapshot_part(asks[0], b"new");
        finish(&mut fanout, asks[0]);
        fanout.output(b"first of run 2");
        let (messages, _) = drain(&mut fanout, &A);
        let last_snapshot = messages
            .iter()
            .rposition(|m| matches!(m, ToDevice::Snapshot { run: 2, seq: 1, .. }))
            .expect("a run-2 snapshot");
        assert!(matches!(
            messages[last_snapshot + 1],
            ToDevice::Update { run: 2, seq: 2, .. }
        ));
        assert!(
            fanout.hello(2).is_empty(),
            "the same run again changes nothing"
        );
    }

    #[test]
    fn a_skip_the_daemon_made_for_the_window_restarts_every_device() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        following(&mut fanout, A, b"a");
        let asks = fanout.screen();
        assert_eq!(asks.len(), 1);
        fanout.output(b"dropped");
        fanout.snapshot_part(asks[0], b"after the skip");
        finish(&mut fanout, asks[0]);
        let (messages, _) = drain(&mut fanout, &A);
        assert!(matches!(
            messages.last(),
            Some(ToDevice::Snapshot { skipped: true, .. })
        ));
    }

    #[test]
    fn an_answer_to_an_older_ask_is_ignored() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        let old = fanout.open(A, false).expect("asks");
        let new = fanout.screen()[0];
        assert_ne!(old, new);
        fanout.snapshot_part(old, b"old");
        finish(&mut fanout, old);
        assert!(
            drain(&mut fanout, &A).0.is_empty(),
            "still waiting for the newer one"
        );
        fanout.snapshot_part(new, b"new");
        finish(&mut fanout, new);
        assert_eq!(drain(&mut fanout, &A).0.len(), 1);
    }

    #[test]
    fn a_device_resyncs_at_most_once_a_second() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        following(&mut fanout, A, b"a");
        let now = Instant::now();
        assert!(fanout.resync(&A, now).is_some());
        assert!(fanout.resync(&A, now).is_none());
        assert!(fanout
            .resync(&A, now + crate::screen::RESYNC_EVERY)
            .is_some());
        assert!(
            fanout.resync(&B, now).is_none(),
            "a device that never opened it"
        );
    }

    #[test]
    fn a_dialog_change_is_stamped_with_the_update_that_drew_it() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        fanout.output(b"one");
        fanout.output(b"the dialog");
        assert_eq!(fanout.dialog(40, &mut Vec::new()), Some(2));
        assert_eq!(
            fanout.dialog(40, &mut Vec::new()),
            None,
            "the same generation is no change"
        );
        fanout.output(b"three");
        assert_eq!(fanout.dialog(41, &mut Vec::new()), Some(3));
    }

    #[test]
    fn closing_stops_the_stream_and_counts_the_onlookers() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        following(&mut fanout, A, b"a");
        following(&mut fanout, B, b"b");
        assert_eq!(fanout.open_count(), 2);
        fanout.close(&A);
        assert_eq!(fanout.open_count(), 1);
        fanout.output(b"x");
        assert_eq!(fanout.pop(&A), Pop::Empty);
    }

    #[test]
    fn an_overflowing_device_is_asked_for_at_once_not_when_its_writer_comes_back() {
        // The writer of a slow device is stuck in a network write, so it
        // can't pop the skip; the snapshot is asked for as the queue skips.
        let mut fanout = every_chunk(4096);
        fanout.hello(1);
        following(&mut fanout, A, b"a");
        let mut asks = Vec::new();
        for i in 0..200 {
            asks.extend(fanout.output(format!("chunk {i:03} {}", "x".repeat(64)).as_bytes()));
        }
        assert_eq!(asks.len(), 1, "asked once, as it skipped");
        fanout.snapshot_part(asks[0], b"now");
        finish(&mut fanout, asks[0]);
        let (messages, more) = drain(&mut fanout, &A);
        assert_eq!(
            more,
            Vec::<RequesterId>::new(),
            "no second ask when the writer pops"
        );
        assert!(messages
            .iter()
            .any(|m| matches!(m, ToDevice::Snapshot { skipped: true, .. })));
    }

    #[test]
    fn a_new_run_counts_its_first_dialog_even_at_a_generation_seen_before() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        fanout.output(b"x");
        assert_eq!(fanout.dialog(1, &mut Vec::new()), Some(1));
        fanout.hello(2);
        fanout.output(b"y");
        assert_eq!(
            fanout.dialog(1, &mut Vec::new()),
            Some(1),
            "another daemon, another count"
        );
    }

    #[test]
    fn a_device_has_a_session_open_once() {
        let mut fanout = every_chunk(1 << 20);
        fanout.hello(1);
        assert!(!fanout.is_open(&A));
        following(&mut fanout, A, b"a");
        assert!(fanout.is_open(&A));
    }
}
