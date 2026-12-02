//! How many bytes a working Claude Code session's screen costs a remote
//! device: a measurement, not a check. Run it by hand:
//!
//! `cargo test -p kriyon-remote --test screen_bytes -- --ignored --nocapture`
//!
//! It replays a minute of synthetic Ink output (no recording of Claude Code
//! is kept in the repo): a spinner line whose verb shimmers in 24-bit colour,
//! its timer and token count, the input box and footer under it, redrawn
//! every 60 to 100 ms; now and then a redraw the PTY read split in two, and
//! every few seconds a tool's output printed above. Two renderers: Ink's
//! log-update (every frame erases and rewrites the whole live region) and a
//! line-diff one (only the spinner line is rewritten).
//!
//! It prints the bytes of the encoded messages for:
//! (a) one update per chunk, each its own zstd frame (before coalescing);
//! (b) the fan-out as it ships (coalesced, each update its own frame);
//! (c) (b), compressed by one zstd stream per device that keeps its window
//!     across updates (context takeover, window 2^17).

// A measurement run by hand: readable string building and approximate
// rates matter more here than allocations or exact casts.
#![allow(
    clippy::format_push_string,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use std::io::Write;
use std::time::{Duration, Instant};

use kriyon_remote::codec::encode;
use kriyon_remote::compress::{compress, Kind};
use kriyon_remote::fanout::{pack_snapshot, Pop, SessionFanout};
use kriyon_remote::message::ToDevice;

const PHONE: [u8; 32] = [1; 32];
const WIDTH: usize = 100;

/// A small deterministic random source.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

#[derive(Clone, Copy)]
enum Renderer {
    LogUpdate,
    LineDiff,
}

/// The spinner line at `frame`, `secs` into the turn.
fn spinner(frame: usize, secs: u64, tokens: u64) -> String {
    const GLYPHS: [&str; 6] = ["·", "✢", "✳", "✶", "✻", "✽"];
    let verb = "Pondering…";
    let mut line = format!("\x1b[38;2;215;119;87m{}\x1b[39m ", GLYPHS[frame % 6]);
    let lit = frame % (verb.chars().count() + 4);
    for (at, ch) in verb.chars().enumerate() {
        let (r, g, b) = if at.abs_diff(lit) <= 1 {
            (235, 159, 127)
        } else {
            (215, 119, 87)
        };
        line.push_str(&format!("\x1b[38;2;{r};{g};{b}m{ch}"));
    }
    line.push_str(&format!(
        "\x1b[39m \x1b[2m(esc to interrupt · {secs}s · ↓ {:.1}k tokens)\x1b[22m",
        tokens as f64 / 1000.0
    ));
    line
}

/// The live region under the spinner: input box and footer.
fn rest_of_region() -> Vec<String> {
    let bar = "─".repeat(WIDTH - 2);
    vec![
        String::new(),
        format!("\x1b[2m╭{bar}╮\x1b[22m"),
        format!(
            "\x1b[2m│\x1b[22m > {:<w$}\x1b[2m│\x1b[22m",
            "",
            w = WIDTH - 5
        ),
        format!("\x1b[2m╰{bar}╯\x1b[22m"),
        "  \x1b[2m? for shortcuts\x1b[22m".to_string(),
    ]
}

/// One redraw of the live region.
fn redraw(renderer: Renderer, frame: usize, secs: u64, tokens: u64) -> Vec<u8> {
    let region = rest_of_region();
    let mut out = String::new();
    match renderer {
        Renderer::LogUpdate => {
            // log-update: erase every line of the last frame, write it anew.
            for _ in 0..=region.len() {
                out.push_str("\x1b[2K\x1b[1A");
            }
            out.push_str("\x1b[2K\x1b[G");
            out.push_str(&spinner(frame, secs, tokens));
            for line in &region {
                out.push('\n');
                out.push_str(line);
            }
        }
        Renderer::LineDiff => {
            let up = region.len();
            out.push_str(&format!("\x1b[{up}A\r\x1b[2K"));
            out.push_str(&spinner(frame, secs, tokens));
            out.push_str(&format!("\x1b[{up}B\r"));
        }
    }
    out.into_bytes()
}

/// A tool's output printed above the live region.
fn tool_output(random: &mut Lcg, n: usize) -> Vec<u8> {
    let mut out = String::from("\x1b[2K\x1b[G");
    out.push_str(&format!(
        "\x1b[38;2;78;186;101m⏺\x1b[39m \x1b[1mBash\x1b[22m(cargo test -p crate{n})\r\n"
    ));
    for line in 0..(8 + random.next(24)) {
        out.push_str(&format!(
            "  ⎿  test module_{n}::case_{line:03}_does_what_it_says ... ok\r\n"
        ));
    }
    out.into_bytes()
}

/// A minute of a working session: `(ms since start, chunk)`.
fn session(renderer: Renderer) -> Vec<(u64, Vec<u8>)> {
    let mut random = Lcg(7);
    let mut chunks = Vec::new();
    let (mut at, mut frame, mut tokens, mut next_tool) = (0_u64, 0_usize, 1200_u64, 3000_u64);
    while at < 60_000 {
        if at >= next_tool {
            chunks.push((at, tool_output(&mut random, frame)));
            next_tool = at + 2000 + random.next(4000);
        }
        tokens += random.next(40);
        let bytes = redraw(renderer, frame, at / 1000, tokens);
        if random.next(5) == 0 {
            // A redraw the PTY read in two.
            let cut = bytes.len() / 2;
            chunks.push((at, bytes[..cut].to_vec()));
            chunks.push((at + 1, bytes[cut..].to_vec()));
        } else {
            chunks.push((at, bytes));
        }
        frame += 1;
        at += 60 + random.next(41);
    }
    chunks
}

/// (a): every chunk its own update and frame.
fn per_chunk(chunks: &[(u64, Vec<u8>)]) -> (usize, usize) {
    let total = chunks
        .iter()
        .enumerate()
        .map(|(seq, (_, bytes))| {
            let packed = compress(Kind::Update, bytes).expect("compress");
            frame_len(seq as u64, packed)
        })
        .sum();
    (chunks.len(), total)
}

fn frame_len(seq: u64, bytes: Vec<u8>) -> usize {
    encode(&ToDevice::Update {
        run: u64::MAX / 3,
        seq,
        bytes,
    })
    .expect("encode")
    .len()
}

/// The updates the fan-out sends a following device, as its writer would
/// pop them: their raw bytes and their encoded size.
fn coalesced(chunks: &[(u64, Vec<u8>)], window: Duration) -> Vec<(Vec<u8>, usize)> {
    let start = Instant::now();
    let mut fanout = SessionFanout::new(1 << 22)
        .expect("fanout")
        .with_coalesce(window);
    fanout.hello(1);
    let id = fanout.open(PHONE).expect("asks");
    fanout.snapshot_part(id, b"screen");
    let to_pack = fanout
        .snapshot_end(id, (WIDTH as u16, 40), &mut Vec::new())
        .expect("to pack");
    let packed = pack_snapshot(
        &mut kriyon_remote::compress::Packer::new().expect("packer"),
        &to_pack,
    );
    fanout.snapshot_packed(&to_pack, packed);
    let mut sent = Vec::new();
    let mut drain = |fanout: &mut SessionFanout, until: Option<Instant>| loop {
        match fanout.pop(&PHONE) {
            Pop::Frame(frame) => {
                if let Ok(Some(kriyon_remote::codec::Decoded::Message(ToDevice::Update {
                    bytes,
                    ..
                }))) = {
                    let mut decoder = kriyon_remote::codec::Decoder::<ToDevice>::new();
                    decoder.push(&frame);
                    decoder.next_message()
                } {
                    let raw =
                        kriyon_remote::compress::decompress(Kind::Update, &bytes).expect("update");
                    sent.push((raw, frame.len()));
                }
            }
            Pop::Wait(at) if until.is_none_or(|until| at <= until) => {
                fanout.flush_due(at);
            }
            _ => break,
        }
    };
    for (ms, bytes) in chunks {
        let now = start + Duration::from_millis(*ms);
        drain(&mut fanout, Some(now));
        fanout.output_at(bytes, now);
    }
    drain(&mut fanout, None);
    sent
}

/// (c): the coalesced updates through one zstd stream kept for the device.
fn context_takeover(updates: &[(Vec<u8>, usize)]) -> usize {
    use zstd::zstd_safe::CParameter;
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).expect("encoder");
    encoder
        .set_parameter(CParameter::WindowLog(17))
        .expect("window");
    updates
        .iter()
        .enumerate()
        .map(|(seq, (raw, _))| {
            encoder.write_all(raw).expect("write");
            encoder.flush().expect("flush");
            let block = std::mem::take(encoder.get_mut());
            frame_len(seq as u64, block)
        })
        .sum()
}

#[test]
#[ignore = "a measurement: run by hand with --ignored --nocapture"]
fn screen_bytes_of_a_working_session() {
    for (name, renderer) in [
        ("log-update", Renderer::LogUpdate),
        ("line-diff", Renderer::LineDiff),
    ] {
        let chunks = session(renderer);
        let raw: usize = chunks.iter().map(|(_, bytes)| bytes.len()).sum();
        let (a_count, a) = per_chunk(&chunks);
        let updates = coalesced(&chunks, kriyon_remote::fanout::COALESCE);
        let b: usize = updates.iter().map(|(_, len)| len).sum();
        let c = context_takeover(&updates);
        let percent = |x: usize, of: usize| 100.0 * (1.0 - x as f64 / of as f64);
        println!("{name}: 60 s, {raw} raw bytes in {a_count} chunks");
        println!(
            "  (a) per chunk:      {a_count:5} msgs {a:7} B  {:6.0} B/s",
            a as f64 / 60.0
        );
        println!(
            "  (b) coalesced:      {:5} msgs {b:7} B  {:6.0} B/s  ({:.0}% under a)",
            updates.len(),
            b as f64 / 60.0,
            percent(b, a)
        );
        println!(
            "  (c) + takeover:     {:5} msgs {c:7} B  {:6.0} B/s  ({:.0}% under b)",
            updates.len(),
            c as f64 / 60.0,
            percent(c, b)
        );
        for ms in [100, 200] {
            let wider = coalesced(&chunks, Duration::from_millis(ms));
            let size: usize = wider.iter().map(|(_, len)| len).sum();
            println!(
                "  (b) at {ms} ms:      {:5} msgs {size:7} B  {:6.0} B/s; with takeover {:6.0} B/s",
                wider.len(),
                size as f64 / 60.0,
                context_takeover(&wider) as f64 / 60.0
            );
        }
    }
}
