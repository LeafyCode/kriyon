//! Sending [Readable view] entries (spec §6, "Sending"): one [`EntryBook`]
//! per session numbers the entries, one [`EntryReader`] per reading device
//! sends it only what is new or changed.
//!
//! The book keeps the window in `seq` order, which is the order a device
//! shows: a new entry gets the next `seq`, and when one would not come last
//! (an entry gone from the middle, or the "older" note appearing at the
//! start) the book numbers the whole window again and every reader starts
//! over from a reset.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use kriyon_core::readable::{EntryKind, Keyed, OLDER_KEY, WINDOW};

use crate::message::{Entry, ToDevice};

/// What an answered question's entry becomes.
pub const ANSWERED: &str = "Answered";

/// The most bytes of one `Entries` message, framing included (spec §6).
pub const ENTRIES_MESSAGE_MAX: usize = 64 * 1024;

/// Room kept in a message for its tag, length and `reset`.
const MESSAGE_ROOM: usize = 32;

/// The most entries in one page of older ones (spec §6); fewer when they
/// would not fit in one message.
pub const OLDER_PAGE: usize = 50;

/// A session's entries, numbered.
#[derive(Debug)]
pub struct EntryBook {
    next_seq: u64,
    /// The first `seq` of the current numbering: a reader that knows an
    /// older one starts over.
    numbering: u64,
    /// The `seq` each key has in this numbering.
    seqs: HashMap<String, u64>,
    /// Answered questions' keys, kept as notes until they fall off.
    answered: HashSet<String>,
    /// The window, in `seq` order, with each entry's key.
    window: Vec<(String, Entry)>,
    /// Every entry, oldest first, the window cut from: older pages come
    /// from here.
    all: Vec<Keyed>,
}

impl Default for EntryBook {
    fn default() -> Self {
        Self {
            next_seq: 1,
            numbering: 1,
            seqs: HashMap::new(),
            answered: HashSet::new(),
            window: Vec::new(),
            all: Vec::new(),
        }
    }
}

impl EntryBook {
    /// Every entry as built now ([`kriyon_core::readable::all_entries`]):
    /// the window is their newest ([`kriyon_core::readable::window`]).
    pub fn update(&mut self, all: Vec<Keyed>) {
        let built = kriyon_core::readable::window(&all);
        self.all = all;
        let now: HashSet<&str> = built.iter().map(|entry| entry.key.as_str()).collect();
        // A question showing again (its dialog flickered) is no longer
        // answered.
        self.answered.retain(|key| !now.contains(key.as_str()));
        // A question no longer showing was answered: it stays, as a note.
        for (key, entry) in &self.window {
            if matches!(entry.kind, EntryKind::Asking { .. }) && !now.contains(key.as_str()) {
                self.answered.insert(key.clone());
            }
        }
        // Gone from the middle (not off the old end, not answered): the
        // device would keep it, so number everything again. Off the old end
        // means before every entry still kept; the "older" note at the
        // start doesn't count.
        let mut kept_seen = false;
        let mut gone_from_middle = false;
        for (key, _) in &self.window {
            if key == OLDER_KEY || self.answered.contains(key) {
                continue;
            }
            if now.contains(key.as_str()) {
                kept_seen = true;
            } else if kept_seen {
                gone_from_middle = true;
            }
        }
        if gone_from_middle || !self.in_order(&built) {
            self.number_again();
        }
        let mut window: Vec<(String, Entry)> = Vec::with_capacity(built.len());
        for Keyed { key, kind } in built {
            // The "older" note is always first: seq 0, never numbered.
            let seq = if key == OLDER_KEY {
                0
            } else if let Some(seq) = self.seqs.get(&key) {
                *seq
            } else {
                let seq = self.next_seq;
                self.next_seq += 1;
                self.seqs.insert(key.clone(), seq);
                seq
            };
            window.push((key, Entry { seq, kind }));
        }
        // Answered notes fall off the old end like the rest.
        let first = window
            .iter()
            .filter(|(key, _)| key != OLDER_KEY)
            .map(|(_, entry)| entry.seq)
            .min();
        let seqs = &self.seqs;
        self.answered.retain(|key| {
            seqs.get(key)
                .is_some_and(|seq| first.is_some_and(|first| *seq > first))
        });
        for key in &self.answered {
            if let Some(seq) = self.seqs.get(key) {
                window.push((
                    key.clone(),
                    Entry {
                        seq: *seq,
                        kind: EntryKind::Note {
                            text: ANSWERED.into(),
                        },
                    },
                ));
            }
        }
        window.sort_by_key(|(_, entry)| entry.seq);
        let keep: HashSet<&str> = window.iter().map(|(key, _)| key.as_str()).collect();
        self.seqs.retain(|key, _| keep.contains(key.as_str()));
        self.window = window;
    }

    /// The lowest `seq` in the window past the "older" note: a device drops
    /// what it has below it, other than that note (seq 0).
    #[must_use]
    pub fn from(&self) -> u64 {
        self.window
            .iter()
            .map(|(_, entry)| entry.seq)
            .find(|seq| *seq > 0)
            .unwrap_or(self.next_seq)
    }

    /// The answer to a device's `OlderEntries` `request`: the page of the
    /// session's entries just older than the entry `cursor` names, or, with
    /// no cursor, than the window's entry `below`. One the session no
    /// longer has (a rewind) starts again below the window, with `restart`.
    #[must_use]
    pub fn older(&self, request: u32, below: u64, cursor: &str) -> ToDevice {
        let all = &self.all;
        let named = if cursor.is_empty() {
            self.window
                .iter()
                .find(|(_, entry)| below > 0 && entry.seq == below)
                .map(|(key, _)| key.as_str())
        } else {
            (cursor.len() <= crate::message::MAX_OLDER_CURSOR).then_some(cursor)
        };
        let found = named.and_then(|key| all.iter().position(|entry| entry.key == key));
        let restart = found.is_none();
        let end = found.unwrap_or_else(|| all.len().saturating_sub(WINDOW));
        // From just below `end` back, as many as fit.
        let mut start = end;
        let mut size = MESSAGE_ROOM + crate::message::MAX_OLDER_CURSOR;
        while start > 0 && end - start < OLDER_PAGE {
            let entry = Entry {
                seq: 0,
                kind: all[start - 1].kind.clone(),
            };
            let len = postcard::to_allocvec(&entry)
                .map_or(ENTRIES_MESSAGE_MAX, |bytes| bytes.len() + NESTED_LENGTH_MAX);
            if size + len > ENTRIES_MESSAGE_MAX {
                break;
            }
            size += len;
            start -= 1;
        }
        ToDevice::OlderEntries {
            request,
            entries: all[start..end]
                .iter()
                .map(|entry| Entry {
                    seq: 0,
                    kind: entry.kind.clone(),
                })
                .collect(),
            cursor: all
                .get(start)
                .filter(|_| start < end)
                .map_or_else(String::new, |entry| entry.key.clone()),
            more: start > 0,
            restart,
        }
    }

    /// The window, in `seq` order.
    #[must_use]
    pub fn window(&self) -> Vec<&Entry> {
        self.window.iter().map(|(_, entry)| entry).collect()
    }

    /// Whether the keys this numbering knows come in `built` in `seq` order,
    /// and every new one after them: so new entries can be numbered on.
    fn in_order(&self, built: &[Keyed]) -> bool {
        let mut last = 0;
        let mut new_seen = false;
        for entry in built.iter().filter(|entry| entry.key != OLDER_KEY) {
            match self.seqs.get(&entry.key) {
                Some(seq) if new_seen || *seq <= last => return false,
                Some(seq) => last = *seq,
                None => new_seen = true,
            }
        }
        true
    }

    fn number_again(&mut self) {
        self.numbering = self.next_seq;
        self.seqs.clear();
        self.answered.clear();
    }
}

/// One reading device: what it was sent.
#[derive(Debug)]
pub struct EntryReader {
    /// The numbering it knows; `None` before its first batch.
    numbering: Option<u64>,
    /// A hash of each entry it has, by `seq`.
    sent: HashMap<u64, u64>,
    /// The last batch sent ended with a new newest entry: a device that has
    /// that entry had every message sent before it, so all it was sent.
    newest_last: bool,
}

impl EntryReader {
    /// A device asked with `RequestEntries` and nothing to resume
    /// ([`Self::resume`]): it gets the window, with a reset.
    #[must_use]
    pub fn new() -> Self {
        Self {
            numbering: None,
            sent: HashMap::new(),
            newest_last: false,
        }
    }

    /// This reader again, for its device back with `RequestEntries {
    /// since }`, when the device surely has all it was sent: it then gets
    /// only what changed meanwhile. That is when `since` is the newest
    /// entry it was sent and either its stream stayed open (`live`: what
    /// was sent on it arrived) or that entry came last of all it was sent.
    /// Otherwise `None`: `since` can't say whether an entry changed in a
    /// message lost with the stream, so it starts over with a reset (a new
    /// numbering since starts over in [`Self::next`] too).
    #[must_use]
    pub fn resume(self, since: u64, live: bool) -> Option<Self> {
        let has_all = self.numbering.is_some()
            && since > 0
            && self.sent.keys().max() == Some(&since)
            && (live || self.newest_last);
        has_all.then_some(self)
    }

    /// Its queue overflowed: the next batch starts it over.
    pub fn start_over(&mut self) {
        self.numbering = None;
        self.sent.clear();
        self.newest_last = false;
    }

    /// The messages that bring it up to `book`: none when it is.
    pub fn next(&mut self, book: &EntryBook) -> Vec<ToDevice> {
        let reset = self.numbering != Some(book.numbering);
        if reset {
            self.sent.clear();
            self.numbering = Some(book.numbering);
        }
        // What fell off the window is the device's to drop (`from`).
        let window: HashSet<u64> = book.window.iter().map(|(_, entry)| entry.seq).collect();
        self.sent.retain(|seq, _| window.contains(seq));
        let changed: Vec<Entry> = book
            .window
            .iter()
            .map(|(_, entry)| entry)
            .filter(|entry| self.sent.get(&entry.seq) != Some(&hash(&entry.kind)))
            .cloned()
            .collect();
        if changed.is_empty() && !reset {
            return Vec::new();
        }
        // In `seq` order, so a new newest entry goes last, in the last message.
        let newest = self.sent.keys().max().copied();
        self.newest_last = changed
            .last()
            .is_some_and(|last| newest.is_none_or(|newest| last.seq > newest));
        for entry in &changed {
            self.sent.insert(entry.seq, hash(&entry.kind));
        }
        batches(changed, reset, book.from())
    }
}

impl Default for EntryReader {
    fn default() -> Self {
        Self::new()
    }
}

fn hash(kind: &EntryKind) -> u64 {
    let mut hasher = DefaultHasher::new();
    kind.hash(&mut hasher);
    hasher.finish()
}

/// `entries` as `Entries` messages within [`ENTRIES_MESSAGE_MAX`]; only the
/// first carries `reset`.
/// The most bytes the length in front of a nested record takes (a varint of
/// a length under [`ENTRIES_MESSAGE_MAX`]).
const NESTED_LENGTH_MAX: usize = 3;

fn batches(entries: Vec<Entry>, reset: bool, from: u64) -> Vec<ToDevice> {
    let mut out = Vec::new();
    let mut batch = Vec::new();
    let mut size = MESSAGE_ROOM;
    for entry in entries {
        // Its bytes and the length in front of them (a nested record).
        let len = postcard::to_allocvec(&entry)
            .map_or(ENTRIES_MESSAGE_MAX, |bytes| bytes.len() + NESTED_LENGTH_MAX);
        if !batch.is_empty() && size + len > ENTRIES_MESSAGE_MAX {
            out.push(ToDevice::Entries {
                entries: std::mem::take(&mut batch),
                reset: reset && out.is_empty(),
                from,
            });
            size = MESSAGE_ROOM;
        }
        size += len;
        batch.push(entry);
    }
    if !batch.is_empty() || out.is_empty() {
        out.push(ToDevice::Entries {
            entries: batch,
            reset: reset && out.is_empty(),
            from,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A question is answered from a device's choices as often as in the
    /// terminal now (ADR-0063): the note says only that it was answered.
    #[test]
    fn an_answered_question_says_so_without_naming_where() {
        assert_eq!(ANSWERED, "Answered");
    }
    use kriyon_core::readable::{EntryKind, Keyed, WINDOW};

    fn keyed(key: &str, text: &str) -> Keyed {
        Keyed {
            key: key.into(),
            kind: EntryKind::Note { text: text.into() },
        }
    }

    fn claude(key: &str, text: &str, done: bool) -> Keyed {
        Keyed {
            key: key.into(),
            kind: EntryKind::Claude {
                text: text.into(),
                done,
            },
        }
    }

    fn sent(messages: &[ToDevice]) -> (Vec<(u64, EntryKind)>, bool) {
        let mut out = Vec::new();
        let mut reset = false;
        for message in messages {
            let ToDevice::Entries {
                entries,
                reset: this,
                ..
            } = message
            else {
                panic!("entries: {message:?}");
            };
            reset |= *this;
            out.extend(entries.iter().map(|entry| (entry.seq, entry.kind.clone())));
        }
        (out, reset)
    }

    #[test]
    fn a_reader_gets_the_window_then_only_what_is_new_or_changed() {
        let mut book = EntryBook::default();
        book.update(vec![keyed("a", "A"), claude("b", "Hal", false)]);
        let mut reader = EntryReader::new();
        let (first, reset) = sent(&reader.next(&book));
        assert!(reset);
        assert_eq!(first.len(), 2);
        assert_eq!(reader.next(&book), Vec::new(), "nothing changed");
        book.update(vec![
            keyed("a", "A"),
            claude("b", "Half done.", true),
            keyed("c", "C"),
        ]);
        let (then, reset) = sent(&reader.next(&book));
        assert!(!reset);
        assert_eq!(
            then,
            vec![
                (
                    first[1].0,
                    EntryKind::Claude {
                        text: "Half done.".into(),
                        done: true
                    }
                ),
                (first[1].0 + 1, EntryKind::Note { text: "C".into() }),
            ]
        );
    }

    /// A reader read to its newest entry, as `next` left it.
    fn read(book: &EntryBook) -> (EntryReader, u64) {
        let mut reader = EntryReader::new();
        let (got, _) = sent(&reader.next(book));
        let highest = got.iter().map(|(seq, _)| *seq).max().expect("entries");
        (reader, highest)
    }

    #[test]
    fn a_device_back_with_all_it_was_sent_gets_only_what_changed_meanwhile() {
        let mut book = EntryBook::default();
        book.update(vec![keyed("a", "A"), claude("b", "Hal", false)]);
        let (reader, highest) = read(&book);
        // Away (its stream gone), the reply finished and one came after it.
        book.update(vec![
            keyed("a", "A"),
            claude("b", "Half done.", true),
            keyed("c", "C"),
        ]);
        let mut back = reader.resume(highest, false).expect("resumes");
        let (got, reset) = sent(&back.next(&book));
        assert!(!reset);
        assert_eq!(got.len(), 2, "the reply and the new note: {got:?}");
    }

    #[test]
    fn a_device_that_may_have_missed_what_it_was_sent_starts_over() {
        let mut book = EntryBook::default();
        book.update(vec![keyed("a", "A"), claude("b", "Hal", false)]);
        let (mut reader, highest) = read(&book);
        // Sent a change after its newest entry: on a stream that ended, the
        // device may not have had it, and `since` can't say.
        book.update(vec![keyed("a", "A"), claude("b", "Half", false)]);
        assert_eq!(sent(&reader.next(&book)).0.len(), 1);
        let reader = reader
            .resume(highest, true)
            .expect("on its live stream, it had all");
        assert!(reader.resume(highest, false).is_none(), "on a new one");
    }

    #[test]
    fn a_device_that_has_other_than_it_was_sent_starts_over() {
        let mut book = EntryBook::default();
        book.update(vec![keyed("a", "A"), keyed("b", "B")]);
        let (reader, highest) = read(&book);
        assert!(reader.resume(highest - 1, true).is_none(), "has less");
        let (reader, highest) = read(&book);
        assert!(reader.resume(0, true).is_none(), "has nothing");
        let (mut reader, _) = read(&book);
        reader.start_over();
        assert!(reader.resume(highest, true).is_none(), "its queue dropped");
    }

    #[test]
    fn an_answered_question_becomes_a_note_in_its_place() {
        let mut book = EntryBook::default();
        let ask = Keyed {
            key: "ask:t".into(),
            kind: EntryKind::Asking {
                header: "H".into(),
                question: "Q?".into(),
                options: vec![],
            },
        };
        book.update(vec![keyed("a", "A"), ask]);
        let mut reader = EntryReader::new();
        let (first, _) = sent(&reader.next(&book));
        book.update(vec![keyed("a", "A"), keyed("b", "B")]);
        let (then, reset) = sent(&reader.next(&book));
        assert!(!reset);
        assert_eq!(
            then,
            vec![
                (
                    first[1].0,
                    EntryKind::Note {
                        text: ANSWERED.into()
                    }
                ),
                (first[1].0 + 1, EntryKind::Note { text: "B".into() }),
            ]
        );
    }

    #[test]
    fn an_entry_gone_from_the_middle_or_one_out_of_order_starts_readers_over() {
        let mut book = EntryBook::default();
        book.update(vec![keyed("a", "A"), keyed("b", "B"), keyed("c", "C")]);
        let mut reader = EntryReader::new();
        let (first, _) = sent(&reader.next(&book));
        // A rewind: "b" went.
        book.update(vec![keyed("a", "A"), keyed("c", "C")]);
        let (then, reset) = sent(&reader.next(&book));
        assert!(reset);
        assert_eq!(then.len(), 2);
        assert!(then[0].0 > first[2].0, "numbered again, never reused");
        // The older note appears at the start: always seq 0, so no reason
        // to start over.
        book.update(vec![keyed(OLDER_KEY, "Older"), keyed("c", "C")]);
        let (older, reset) = sent(&reader.next(&book));
        assert!(!reset);
        assert_eq!(
            older,
            vec![(
                0,
                EntryKind::Note {
                    text: "Older".into()
                }
            )]
        );
        // Falling off the old end is no reason to start over.
        book.update(vec![
            keyed(OLDER_KEY, "Older"),
            keyed("c", "C"),
            keyed("d", "D"),
        ]);
        reader.next(&book);
        book.update(vec![keyed(OLDER_KEY, "Older"), keyed("d", "D")]);
        assert_eq!(reader.next(&book), Vec::new(), "nothing new, no reset");
    }

    #[test]
    fn a_reader_coming_back_gets_the_whole_window_again() {
        // What it had may have changed while it was away (a reply finished,
        // a question answered), or the host started over: it can't tell.
        let mut book = EntryBook::default();
        book.update(vec![keyed("a", "A"), claude("b", "Hal", false)]);
        let mut reader = EntryReader::new();
        book.update(vec![keyed("a", "A"), claude("b", "Half.", true)]);
        let (got, reset) = sent(&reader.next(&book));
        assert!(reset);
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn each_batch_says_where_the_window_starts_past_the_older_note() {
        let mut book = EntryBook::default();
        book.update(vec![keyed("a", "A"), keyed("b", "B"), keyed("c", "C")]);
        let mut reader = EntryReader::new();
        reader.next(&book);
        book.update(vec![
            keyed(OLDER_KEY, "Older"),
            keyed("c", "C"),
            keyed("d", "D"),
        ]);
        let messages = reader.next(&book);
        let ToDevice::Entries { from, .. } = &messages[0] else {
            panic!("entries");
        };
        assert_eq!(*from, 3, "c's seq: a and b fell off");
    }

    #[test]
    fn an_answered_question_falls_off_like_any_entry_and_can_show_again() {
        let ask = || Keyed {
            key: "ask:t".into(),
            kind: EntryKind::Asking {
                header: String::new(),
                question: "Q?".into(),
                options: vec![],
            },
        };
        let mut book = EntryBook::default();
        book.update(vec![keyed("a", "A"), ask()]);
        book.update(vec![keyed("a", "A")]);
        // Shown again (a dialog flickered): one entry, the question.
        book.update(vec![keyed("a", "A"), ask()]);
        let window = book.window();
        assert_eq!(window.len(), 2, "{window:?}");
        assert!(matches!(window[1].kind, EntryKind::Asking { .. }));
        // Answered, then off the old end behind the older note.
        book.update(vec![keyed("a", "A"), keyed("b", "B")]);
        book.update(vec![
            keyed(OLDER_KEY, "Older"),
            keyed("b", "B"),
            keyed("c", "C"),
        ]);
        let texts: Vec<String> = book
            .window()
            .iter()
            .map(|entry| format!("{:?}", entry.kind))
            .collect();
        assert!(
            !texts.iter().any(|text| text.contains(ANSWERED)),
            "{texts:?}"
        );
    }

    #[test]
    fn a_big_window_goes_in_several_messages_each_within_the_limit() {
        let mut book = EntryBook::default();
        let big = "x".repeat(4000);
        book.update(
            (0..60)
                .map(|n| claude(&format!("k{n}"), &big, true))
                .collect(),
        );
        let mut reader = EntryReader::new();
        let messages = reader.next(&book);
        assert!(messages.len() > 1);
        for message in &messages {
            assert!(crate::codec::encode(message).expect("encodes").len() <= ENTRIES_MESSAGE_MAX);
        }
        let ToDevice::Entries { reset, .. } = &messages[1] else {
            panic!("entries");
        };
        assert!(!reset, "only the first resets");
        assert_eq!(sent(&messages).0.len(), 60);
    }

    /// A session of `n` notes, keyed `k0` up, and its book.
    fn paged(n: usize) -> EntryBook {
        let mut book = EntryBook::default();
        book.update((0..n).map(|i| keyed(&format!("k{i}"), "n")).collect());
        book
    }

    /// The keys of a page, its cursor, and whether there is more / it
    /// restarted.
    fn page(message: &ToDevice) -> (Vec<String>, String, bool, bool) {
        let ToDevice::OlderEntries {
            entries,
            cursor,
            more,
            restart,
            ..
        } = message
        else {
            panic!("older entries: {message:?}");
        };
        assert!(
            entries.iter().all(|entry| entry.seq == 0),
            "older have none"
        );
        (
            entries
                .iter()
                .map(|entry| format!("{:?}", entry.kind))
                .collect(),
            cursor.clone(),
            *more,
            *restart,
        )
    }

    #[test]
    fn the_first_older_page_ends_just_below_the_window() {
        let book = paged(WINDOW + 60);
        let message = book.older(7, book.from(), "");
        let ToDevice::OlderEntries { request, .. } = &message else {
            panic!("older entries");
        };
        assert_eq!(*request, 7, "named by the device's request");
        let (entries, cursor, more, restart) = page(&message);
        assert_eq!(entries.len(), OLDER_PAGE);
        assert_eq!(cursor, "k10", "the oldest sent");
        assert!(more && !restart);
    }

    #[test]
    fn the_next_older_page_goes_on_from_the_cursor_to_the_start() {
        let book = paged(WINDOW + 60);
        let (entries, cursor, more, restart) = page(&book.older(8, book.from(), "k10"));
        assert_eq!(entries.len(), 10, "k0 to k9");
        assert_eq!(cursor, "k0");
        assert!(!more && !restart);
    }

    #[test]
    fn a_cursor_gone_from_the_session_starts_again_below_the_window() {
        let book = paged(WINDOW + 60);
        let (entries, cursor, more, restart) = page(&book.older(9, book.from(), "gone"));
        assert!(restart, "the device drops the older entries it has");
        assert_eq!(
            (entries.len(), cursor.as_str(), more),
            (OLDER_PAGE, "k10", true)
        );
        let too_long = "k".repeat(crate::message::MAX_OLDER_CURSOR + 1);
        assert!(page(&book.older(9, book.from(), &too_long)).3);
    }

    #[test]
    fn a_first_page_below_an_entry_no_longer_in_the_window_starts_below_the_window() {
        let book = paged(WINDOW + 60);
        let (entries, cursor, _, restart) = page(&book.older(1, 9999, ""));
        assert!(restart);
        assert_eq!((entries.len(), cursor.as_str()), (OLDER_PAGE, "k10"));
    }

    #[test]
    fn a_session_within_its_window_has_nothing_older() {
        let book = paged(5);
        let (entries, cursor, more, restart) = page(&book.older(1, book.from(), ""));
        assert!(entries.is_empty() && cursor.is_empty() && !more && !restart);
    }

    #[test]
    fn a_page_of_big_entries_stays_within_one_message() {
        let big = "x".repeat(4000);
        let all: Vec<Keyed> = (0..WINDOW + 60)
            .map(|i| claude(&format!("k{i}"), &big, true))
            .collect();
        let mut book = EntryBook::default();
        book.update(all);
        let message = book.older(1, book.from(), "");
        assert!(crate::codec::encode(&message).expect("encodes").len() <= ENTRIES_MESSAGE_MAX);
        let (entries, _, more, _) = page(&message);
        assert!(!entries.is_empty() && entries.len() < OLDER_PAGE && more);
    }
}
