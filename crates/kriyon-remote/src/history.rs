//! "Show earlier output" (spec §6): a session's [Output history], the raw
//! output that scrolled past, sent to a device that asks with
//! `RequestHistory`. The host compresses it into one zstd frame
//! ([`pack_history`]) and sends it in `History` parts ([`history_parts`]);
//! the device joins and opens them ([`HistoryParts`]). Asked for, never pushed, and never drawn as live
//! output: a device shows it apart from the terminal (ADR-0060).
//!
//! From host minor 3 a device may ask for the newest part alone
//! (`RequestNewestHistory`): the newest [`NEWEST_HISTORY`] bytes, from a
//! line's start ([`newest_history`]), told first how much older output was
//! left out (`HistoryCut`). It shows in about a second even through a slow
//! relay; the whole history is asked for only when the person wants it.

use crate::compress::{compress, decompress, CompressError, Kind, SNAPSHOT_PART_LEN};
use crate::message::ToDevice;

/// The host minor from which a device may ask for the history.
pub const HISTORY_MINOR: u16 = 2;

/// The host minor from which a device may ask for the newest part alone.
pub const NEWEST_HISTORY_MINOR: u16 = 3;

/// The most raw output the newest part holds: about 3,000 lines.
pub const NEWEST_HISTORY: usize = 256 * 1024;

/// The most raw output a history holds: the daemon reads give at most 4 MiB
/// (ADR-0060); a host that gathered more keeps the newest of it.
pub const MAX_HISTORY: usize = 5 * 1024 * 1024;

/// `raw` packed for sending: one zstd frame of its newest [`MAX_HISTORY`]
/// bytes; `None` when there is nothing (or nothing that would compress).
#[must_use]
pub fn pack_history(raw: &[u8]) -> Option<Vec<u8>> {
    let raw = &raw[raw.len().saturating_sub(MAX_HISTORY)..];
    if raw.is_empty() {
        return None;
    }
    compress(Kind::History, raw).ok()
}

/// The newest part of `raw`, at most [`NEWEST_HISTORY`] bytes starting on a
/// line (where one starts in it), and how many older bytes it leaves out.
#[must_use]
pub fn newest_history(raw: &[u8]) -> (&[u8], usize) {
    if raw.len() <= NEWEST_HISTORY {
        return (raw, 0);
    }
    let tail = &raw[raw.len() - NEWEST_HISTORY..];
    let start = tail
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1)
        // A tail of one line: from where it was cut.
        .min(tail.len().saturating_sub(1));
    let newest = &tail[start..];
    (newest, raw.len() - newest.len())
}

/// The messages that answer `RequestNewestHistory` `request`: a
/// `HistoryCut` saying `older` bytes were left out (when any were), then
/// [`history_parts`] of the newest part, [`pack_history`] packed.
#[must_use]
pub fn newest_history_parts(
    request: u32,
    cols: u16,
    packed: Option<&[u8]>,
    older: usize,
) -> Vec<ToDevice> {
    let cut = (older > 0).then(|| ToDevice::HistoryCut {
        request,
        older: u32::try_from(older).unwrap_or(u32::MAX),
    });
    cut.into_iter()
        .chain(history_parts(request, cols, packed))
        .collect()
}

/// The messages that answer `RequestHistory` `request` with a history
/// [`pack_history`] packed, the session `cols` wide now: parts of at most
/// [`SNAPSHOT_PART_LEN`] bytes, or, for none, one part of a `count` of 0.
#[must_use]
pub fn history_parts(request: u32, cols: u16, packed: Option<&[u8]>) -> Vec<ToDevice> {
    let Some(frame) = packed else {
        return vec![ToDevice::History {
            request,
            cols,
            index: 0,
            count: 0,
            bytes: Vec::new(),
        }];
    };
    let chunks = frame.chunks(SNAPSHOT_PART_LEN);
    // At most 5 MiB / ~1 MiB parts, so the count always fits.
    let count = u32::try_from(chunks.len()).unwrap_or(u32::MAX);
    chunks
        .zip(0..)
        .map(|(bytes, index)| ToDevice::History {
            request,
            cols,
            index,
            count,
            bytes: bytes.to_vec(),
        })
        .collect()
}

/// A history the device has, opened: the raw output and the width to draw
/// it at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EarlierOutput {
    pub cols: u16,
    /// Empty when the host had none to send.
    pub bytes: Vec<u8>,
    /// How many bytes of older output the host kept and left out (the
    /// newest part alone was asked for); 0 when this is all of it.
    pub older: u32,
}

/// A device joining the `History` parts of the one request it waits for.
#[derive(Debug)]
pub struct HistoryParts {
    request: u32,
    next: u32,
    bytes: Vec<u8>,
    older: u32,
}

impl HistoryParts {
    /// Waiting for the answer to `request`.
    #[must_use]
    pub fn new(request: u32) -> Self {
        Self {
            request,
            next: 0,
            bytes: Vec::new(),
            older: 0,
        }
    }

    /// Take in `message`: `None` while more parts are to come or for a
    /// message that isn't this answer; the history once the last part is in.
    ///
    /// # Errors
    /// [`CompressError::PartsMismatch`] for a part out of order,
    /// [`CompressError::TooBig`] past [`MAX_HISTORY`], or a frame that won't
    /// open.
    pub fn add(&mut self, message: &ToDevice) -> Result<Option<EarlierOutput>, CompressError> {
        if let ToDevice::HistoryCut { request, older } = message {
            if *request == self.request {
                self.older = *older;
            }
            return Ok(None);
        }
        let ToDevice::History {
            request,
            cols,
            index,
            count,
            bytes,
        } = message
        else {
            return Ok(None);
        };
        if *request != self.request {
            return Ok(None);
        }
        if *count == 0 {
            return Ok(Some(EarlierOutput {
                cols: *cols,
                bytes: Vec::new(),
                older: 0,
            }));
        }
        if *index != self.next || index >= count {
            return Err(CompressError::PartsMismatch);
        }
        if self.bytes.len().saturating_add(bytes.len()) > MAX_HISTORY {
            return Err(CompressError::TooBig);
        }
        self.bytes.extend_from_slice(bytes);
        self.next += 1;
        if self.next < *count {
            return Ok(None);
        }
        Ok(Some(EarlierOutput {
            cols: *cols,
            bytes: decompress(Kind::History, &self.bytes)?,
            older: self.older,
        }))
    }
}

/// How often the host takes up one device's ask for a session's earlier
/// output: each ask makes the daemon send its whole history and the host
/// pack it, so a device that asks nonstop must not make it do that nonstop.
/// An ask that comes too soon is held, never dropped
/// ([`crate::link_policy::Pace`]): the device waits for its answer.
pub const HISTORY_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(test)]
mod tests {
    use super::*;

    fn history_messages(request: u32, cols: u16, raw: &[u8]) -> Vec<ToDevice> {
        history_parts(request, cols, pack_history(raw).as_deref())
    }

    fn join(request: u32, messages: &[ToDevice]) -> EarlierOutput {
        let mut parts = HistoryParts::new(request);
        let mut done = None;
        for message in messages {
            done = parts.add(message).expect("joins");
        }
        done.expect("the last part")
    }

    #[test]
    fn a_history_goes_compressed_and_comes_back_as_it_was() {
        let raw = b"$ cargo test\r\nrunning 3 tests\r\n".repeat(100);
        let messages = history_messages(4, 120, &raw);
        assert_eq!(messages.len(), 1);
        let ToDevice::History { bytes, .. } = &messages[0] else {
            panic!("history");
        };
        assert!(bytes.len() < raw.len(), "compressed");
        assert_eq!(
            join(4, &messages),
            EarlierOutput {
                cols: 120,
                bytes: raw,
                older: 0,
            }
        );
    }

    #[test]
    fn a_big_history_goes_in_parts_each_within_a_message() {
        // Output that hardly compresses.
        let mut seed = 7u32;
        let raw: Vec<u8> = (0..3 * 1024 * 1024)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                seed.to_be_bytes()[0]
            })
            .collect();
        let messages = history_messages(1, 80, &raw);
        assert!(messages.len() > 1);
        for message in &messages {
            assert!(
                crate::codec::encode(message).expect("encodes").len()
                    <= <ToDevice as crate::codec::Wire>::MAX_LEN
            );
        }
        assert_eq!(join(1, &messages).bytes, raw);
    }

    #[test]
    fn no_history_is_one_part_of_none() {
        assert_eq!(
            join(2, &history_messages(2, 80, b"")),
            EarlierOutput {
                cols: 80,
                bytes: Vec::new(),
                older: 0,
            }
        );
    }

    #[test]
    fn more_than_a_history_holds_keeps_the_newest() {
        let mut raw = vec![b'a'; 1024];
        raw.extend(vec![b'b'; MAX_HISTORY]);
        let back = join(1, &history_messages(1, 80, &raw)).bytes;
        assert_eq!(back.len(), MAX_HISTORY);
        assert!(back.iter().all(|byte| *byte == b'b'));
    }

    /// Lines of output, `n` of them, numbered.
    fn lines(n: usize) -> Vec<u8> {
        (0..n)
            .flat_map(|i| format!("line {i:06} of the build\r\n").into_bytes())
            .collect()
    }

    #[test]
    fn the_newest_part_starts_on_a_line_and_says_how_much_is_older() {
        let raw = lines(20_000);
        let (newest, older) = newest_history(&raw);
        assert!(newest.len() <= NEWEST_HISTORY);
        assert!(newest.len() > NEWEST_HISTORY - 64, "most of what fits");
        assert!(newest.starts_with(b"line "), "a whole line first");
        assert!(raw.ends_with(newest));
        assert_eq!(older, raw.len() - newest.len());
        // What fits goes whole.
        let small = lines(10);
        assert_eq!(newest_history(&small), (&small[..], 0));
    }

    #[test]
    fn a_newest_answer_says_what_it_left_out_and_comes_back_with_it() {
        let raw = lines(20_000);
        let (newest, older) = newest_history(&raw);
        let messages = newest_history_parts(3, 100, pack_history(newest).as_deref(), older);
        assert!(matches!(
            messages[0],
            ToDevice::HistoryCut { request: 3, older: o } if o as usize == older
        ));
        let back = join(3, &messages);
        assert_eq!(back.bytes, newest);
        assert_eq!(back.older as usize, older);
        // Nothing left out: no cut said, as a whole answer.
        let small = lines(10);
        let whole = newest_history_parts(3, 100, pack_history(&small).as_deref(), 0);
        assert!(!whole
            .iter()
            .any(|m| matches!(m, ToDevice::HistoryCut { .. })));
        assert_eq!(join(3, &whole).older, 0);
    }

    #[test]
    fn another_requests_answer_is_not_this_one_and_a_part_out_of_order_fails() {
        let messages = history_messages(1, 80, b"output");
        let mut parts = HistoryParts::new(2);
        assert_eq!(parts.add(&messages[0]), Ok(None));
        assert_eq!(parts.add(&ToDevice::Heartbeat { seq: 1, at: 1 }), Ok(None));
        let mut parts = HistoryParts::new(1);
        let late = ToDevice::History {
            request: 1,
            cols: 80,
            index: 1,
            count: 2,
            bytes: vec![1],
        };
        assert_eq!(parts.add(&late), Err(CompressError::PartsMismatch));
    }
}
