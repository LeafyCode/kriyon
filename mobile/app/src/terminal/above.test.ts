import { expect, test } from "@jest/globals";
import { SerializeAddon } from "@xterm/addon-serialize";
import { Terminal } from "@xterm/xterm";
import {
  applyScreenFrame,
  type ScreenFrame,
} from "../../../../src/remote/remoteScreen.ts";
import { aboveText, copyEarlier, copyFrame } from "./above.ts";

const utf8 = new TextEncoder();
const HEADER = "Welcome to Claude Code";

/** A terminal as the page makes them, with its lines readable as text. */
function terminal(cols: number, rows: number, scrollback: number) {
  const term = new Terminal({ allowProposedApi: true, cols, rows, scrollback });
  const reader = new SerializeAddon();
  term.loadAddon(reader);
  return { reader, term };
}

/** Claude Code's screen drawn `cols` wide: its header, then `lines` lines. */
function drawn(cols: number, lines: number): Uint8Array {
  const rule = "─".repeat(cols - 2);
  const said = Array.from({ length: lines }, (_, at) => `line ${at + 1}`);
  return utf8.encode([`╭${rule}╮`, HEADER, `╰${rule}╯`, ...said].join("\r\n"));
}

/** A whole screen from the computer, `cols` × `rows`. */
function screenOf(cols: number, rows: number, bytes: Uint8Array): ScreenFrame {
  return { bytes, cols, kind: "screen", rows, skipped: false };
}

/** The rows of `term`'s screen, as text. */
function rowsOf(term: Terminal): string[] {
  const { active } = term.buffer;
  return Array.from(
    { length: term.rows },
    (_, row) => active.getLine(active.baseY + row)?.translateToString() ?? ""
  );
}

/** How often the header shows in `text`. */
function headers(text: string): number {
  return text.split(HEADER).length - 1;
}

/** The page's two terminals take `frame`: the screen, and the copy. */
async function take(
  screen: Terminal,
  copy: Terminal,
  frame: ScreenFrame
): Promise<void> {
  applyScreenFrame(
    {
      reset: () => screen.reset(),
      resize: (cols, rows) => screen.resize(cols, rows),
      write: (bytes) => screen.write(bytes),
    },
    frame
  );
  await new Promise<void>((done) => copyFrame(copy, frame, done));
  // Everything written before has been read by now.
  await new Promise<void>((done) => screen.write("", done));
}

test("after a new screen at another size, the header shows once across the rows above and the screen", async () => {
  // Seen on a real phone: after the session's size changed, Claude Code's
  // welcome header showed in the rows above the screen and again on it.
  const { term: screen } = terminal(120, 30, 1000);
  const { reader, term: copy } = terminal(120, 30, 500);
  // The computer's screen, 120 wide, nearly full, and the earlier output
  // that drew it, for the rows above.
  await take(screen, copy, screenOf(120, 30, drawn(120, 26)));
  await new Promise<void>((done) =>
    copyEarlier(copy, { bytes: drawn(120, 26), cols: 120, rows: 30 }, done)
  );
  expect(headers(aboveText(copy, reader, 12))).toBe(0);
  // The session went to 80 × 24 and Claude Code drew itself again: the
  // phone hears of both as one new screen.
  await take(screen, copy, screenOf(80, 24, drawn(80, 20)));
  const above = aboveText(copy, reader, 12);
  expect(headers(rowsOf(screen).join("\n"))).toBe(1);
  expect(headers(above)).toBe(0);
});

test("lines that scroll past a new screen show above it, newest at the bottom", async () => {
  const { term: screen } = terminal(80, 5, 1000);
  const { reader, term: copy } = terminal(80, 5, 500);
  await take(screen, copy, screenOf(80, 5, utf8.encode("one\r\ntwo")));
  await take(screen, copy, {
    bytes: utf8.encode("\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven"),
    kind: "output",
  });
  // Two lines scrolled past a screen of five; three rows are free.
  expect(aboveText(copy, reader, 3)).toBe("\r\none\r\ntwo");
  expect(rowsOf(screen)[0]?.trim()).toBe("three");
});

test("with nothing scrolled past, the rows above stay empty", () => {
  const { reader, term: copy } = terminal(80, 5, 500);
  expect(aboveText(copy, reader, 3)).toBe("\r\n\r\n\r\n");
});
