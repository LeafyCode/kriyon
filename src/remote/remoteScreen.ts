import type { SessionQuestion } from "./hostSummary.ts";

/**
 * A paired computer's screen stream, as a remote device draws it: the frames
 * Rust passes on, how one is drawn, and the lines that tell the person what
 * happened. Plain TypeScript that imports only types, so the desktop's
 * Other computers view and the phone app (mobile/app) share it.
 */

/** Where a paired computer's link stands, as Rust reports it. */
export type LinkState = "connecting" | "connected" | "lost" | "removed";

/** What one raw screen frame from Rust says (see `screen_frame` in Rust). */
export type ScreenFrame =
  | { bytes: Uint8Array; kind: "output" }
  | {
      bytes: Uint8Array;
      cols: number;
      kind: "screen";
      rows: number;
      skipped: boolean;
    }
  | { kind: "receipt"; written: boolean }
  | { kind: "refused"; reason: number; words: string };

/** Read one frame: a kind byte, then its fields. `null` for anything else. */
export function decodeScreenFrame(frame: Uint8Array): ScreenFrame | null {
  const [kind] = frame;
  switch (kind) {
    case 0:
      return { bytes: frame.subarray(1), kind: "output" };
    case 1: {
      if (frame.length < 6) {
        return null;
      }
      const view = new DataView(frame.buffer, frame.byteOffset, frame.length);
      return {
        bytes: frame.subarray(6),
        cols: view.getUint16(1),
        kind: "screen",
        rows: view.getUint16(3),
        skipped: frame[5] === 1,
      };
    }
    case 2:
      return frame.length === 2
        ? { kind: "receipt", written: frame[1] === 1 }
        : null;
    case 3:
      // The reason's number, then its words from Rust: one wording for
      // the desktop and the phone.
      return frame.length >= 2
        ? {
            kind: "refused",
            reason: frame[1],
            words: new TextDecoder().decode(frame.subarray(2)),
          }
        : null;
    default:
      return null;
  }
}

/** What a remote screen frame needs of the terminal drawing it. */
export interface ScreenTerm {
  reset: () => void;
  resize: (cols: number, rows: number) => void;
  write: (data: Uint8Array) => void;
}

/** Something to tell the person, from a frame that drew nothing new. */
export type ScreenNote =
  | { kind: "skipped" }
  | { kind: "receipt"; written: boolean }
  | { kind: "refused"; reason: number; words: string };

/**
 * Draw one frame from the other computer. A new screen replaces what is
 * there, at the other computer's size; output follows on. Returns what to
 * tell the person, if anything.
 */
export function applyScreenFrame(
  term: ScreenTerm,
  frame: ScreenFrame
): ScreenNote | null {
  switch (frame.kind) {
    case "screen":
      term.reset();
      term.resize(frame.cols, frame.rows);
      term.write(frame.bytes);
      return frame.skipped ? { kind: "skipped" } : null;
    case "output":
      term.write(frame.bytes);
      return null;
    default:
      return frame;
  }
}

/**
 * An honest receipt for this device's own typing: it reached the session,
 * or that isn't known. Said as "your typing" so it never reads as someone
 * else typing there.
 */
export function receiptLine(written: boolean): string {
  return written
    ? "Your typing reached the computer."
    : "Not sure your typing arrived.";
}

/**
 * What a question asks, as its card shows it: its own words, or where to
 * read it when they aren't known (a permission prompt like Claude's folder
 * trust has no readable text).
 */
export function askLine(text: string | null | undefined): string {
  return text?.trim() ? text : "The question is in the terminal.";
}

/** One way to answer Claude's question: the key it sends, and its label. */
export interface AnswerKey {
  key: string;
  label: string;
}

/** Claude Code takes a choice by its number, one key each: at most nine. */
const MOST_CHOICES = 9;
/**
 * Keys offered when the question's choices aren't known (a permission, the
 * folder trust prompt): its choices may have no numbers, so the highlight is
 * moved and Enter pressed, which every Claude prompt takes.
 */
const MOVE_AND_PICK: AnswerKey[] = [
  { key: "\u001b[A", label: "↑" },
  { key: "\u001b[B", label: "↓" },
  { key: "\r", label: "Enter" },
];

/**
 * How a question is answered from here: each choice's number key when the
 * choices are known, else the arrows and Enter (read against the screen),
 * then Esc. Free typing stays off while Claude asks (ADR-0063); the host
 * refuses a key from a device that hadn't seen the dialog.
 */
export function answerKeys(
  question: SessionQuestion | null | undefined
): AnswerKey[] {
  const options = question?.options ?? [];
  const numbered =
    options.length > 0
      ? options.slice(0, MOST_CHOICES).map((option, i) => ({
          key: String(i + 1),
          label: `${i + 1}. ${option}`,
        }))
      : MOVE_AND_PICK;
  return [...numbered, { key: "\u001b", label: "Esc" }];
}

/**
 * Who typed last in a paired computer's session, when it isn't this one: a
 * hint, not a lock (ADR-0063). Everyone who may type still can.
 */
export function typedLastLine(typing: "host" | "other"): string {
  return typing === "host"
    ? "Someone typed last on that computer."
    : "Another device typed last.";
}

/** The line that says where a paired computer's link stands. */
export function linkLine(state: LinkState): string {
  switch (state) {
    case "lost":
      return "Disconnected, reconnecting. Typing is off.";
    case "removed":
      return "Removed from that computer. Pair again to use it.";
    case "connecting":
      return "Connecting…";
    default:
      return "Connected";
  }
}

/** The line a note from the stream shows under the screen. */
export function noteLine(note: ScreenNote): string {
  switch (note.kind) {
    case "skipped":
      return "Skipped ahead: this computer fell behind, so it shows the screen as it is now.";
    case "receipt":
      return receiptLine(note.written);
    default:
      return note.words || "The other computer refused that.";
  }
}
