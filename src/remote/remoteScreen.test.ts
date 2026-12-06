import { expect, test, vi } from "vitest";
import {
  answerKeys,
  applyScreenFrame,
  askLine,
  decodeScreenFrame,
  linkLine,
  noteLine,
  receiptLine,
} from "./remoteScreen.ts";

function fakeTerm() {
  return { reset: vi.fn(), resize: vi.fn(), write: vi.fn() };
}

test("a new screen clears, takes the other computer's size, then draws", () => {
  const term = fakeTerm();
  const bytes = new Uint8Array([104]);
  const note = applyScreenFrame(term, {
    bytes,
    cols: 120,
    kind: "screen",
    rows: 40,
    skipped: false,
  });
  expect(term.reset).toHaveBeenCalled();
  expect(term.resize).toHaveBeenCalledWith(120, 40);
  expect(term.write).toHaveBeenCalledWith(bytes);
  expect(note).toBeNull();
});

test("a screen sent because this computer fell behind says it skipped ahead", () => {
  const term = fakeTerm();
  expect(
    applyScreenFrame(term, {
      bytes: new Uint8Array(),
      cols: 80,
      kind: "screen",
      rows: 24,
      skipped: true,
    })
  ).toEqual({ kind: "skipped" });
});

test("output is drawn after what is there", () => {
  const term = fakeTerm();
  const bytes = new Uint8Array([1, 2]);
  expect(applyScreenFrame(term, { bytes, kind: "output" })).toBeNull();
  expect(term.write).toHaveBeenCalledWith(bytes);
  expect(term.reset).not.toHaveBeenCalled();
});

test("receipts and refusals draw nothing and come back as notes", () => {
  const term = fakeTerm();
  expect(applyScreenFrame(term, { kind: "receipt", written: true })).toEqual({
    kind: "receipt",
    written: true,
  });
  expect(
    applyScreenFrame(term, { kind: "refused", reason: 3, words: "Not yours." })
  ).toEqual({
    kind: "refused",
    words: "Not yours.",
    reason: 3,
  });
  expect(term.write).not.toHaveBeenCalled();
});

test("receipts say only what is known, about this device's own typing", () => {
  // Seen on a real phone: "Typed on the other computer." read as if
  // someone else had typed, when it meant the phone's keys arrived.
  expect(receiptLine(true)).toBe("Your typing reached the computer.");
  expect(receiptLine(false)).toBe("Not sure your typing arrived.");
});

test("a question says what it asks, or where to read it when that isn't known", () => {
  expect(askLine("Wait for the token?")).toBe("Wait for the token?");
  // Claude's folder-trust prompt has no readable text: "Claude asks."
  // under a "Claude asks" heading said nothing.
  expect(askLine(undefined)).toBe("The question is in the terminal.");
  expect(askLine("  ")).toBe("The question is in the terminal.");
});

test("a refusal says why in Rust's words, or plainly when it has none", () => {
  expect(noteLine({ kind: "refused", reason: 3, words: "Not yours." })).toBe(
    "Not yours."
  );
  expect(noteLine({ kind: "refused", reason: 99, words: "" })).toBe(
    "The other computer refused that."
  );
});

test("a screen frame says what to draw", () => {
  expect(decodeScreenFrame(new Uint8Array([0, 104, 105]))).toEqual({
    bytes: new Uint8Array([104, 105]),
    kind: "output",
  });
  expect(decodeScreenFrame(new Uint8Array([1, 1, 44, 0, 2, 1, 120]))).toEqual({
    bytes: new Uint8Array([120]),
    cols: 300,
    kind: "screen",
    rows: 2,
    skipped: true,
  });
  expect(decodeScreenFrame(new Uint8Array([2, 1]))).toEqual({
    kind: "receipt",
    written: true,
  });
  expect(
    decodeScreenFrame(
      new Uint8Array([3, 3, ...new TextEncoder().encode("Not yours.")])
    )
  ).toEqual({
    kind: "refused",
    reason: 3,
    words: "Not yours.",
  });
  for (const bad of [[], [1, 0, 80], [9, 1]]) {
    expect(decodeScreenFrame(new Uint8Array(bad))).toBeNull();
  }
});

test("each link state has its line", () => {
  expect(linkLine("lost")).toBe("Disconnected, reconnecting. Typing is off.");
  expect(linkLine("removed")).toBe(
    "Removed from that computer. Pair again to use it."
  );
  expect(linkLine("connecting")).toBe("Connecting…");
  expect(linkLine("connected")).toBe("Connected");
});

test("each note from the stream has its line", () => {
  expect(noteLine({ kind: "skipped" })).toBe(
    "Skipped ahead: this computer fell behind, so it shows the screen as it is now."
  );
  expect(noteLine({ kind: "receipt", written: true })).toBe(receiptLine(true));
  expect(noteLine({ kind: "refused", reason: 3, words: "Not yours." })).toBe(
    "Not yours."
  );
});

// A question is answered by its choice's key, never by free typing; the
// host refuses it if this device hadn't seen the dialog (seen_seq).
test("a question's choices become their number keys, then Esc", () => {
  expect(
    answerKeys({ options: ["Red", "Blue"], text: "Favourite colour?" })
  ).toEqual([
    { key: "1", label: "1. Red" },
    { key: "2", label: "2. Blue" },
    { key: "\u001b", label: "Esc" },
  ]);
});

// Some prompts (the folder trust prompt) list their choices without numbers,
// so a guessed number could pick the wrong one: move the highlight and
// press Enter instead, which every Claude prompt takes.
test("a dialog without known choices offers the arrows, Enter and Esc", () => {
  expect(answerKeys(null)).toEqual([
    { key: "\u001b[A", label: "↑" },
    { key: "\u001b[B", label: "↓" },
    { key: "\r", label: "Enter" },
    { key: "\u001b", label: "Esc" },
  ]);
});

test("no more than nine choices: one key each", () => {
  const options = Array.from({ length: 12 }, (_, i) => `o${i}`);
  expect(answerKeys({ options, text: "" })).toHaveLength(10);
});
