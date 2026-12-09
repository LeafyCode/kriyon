/**
 * The rows free above the computer's screen (see page.ts) show the lines
 * that scrolled past it. They are read from the copy, a terminal never
 * shown that takes every frame the screen takes and, when asked, the
 * newest earlier output: what scrolled past the copy's screen is what is
 * above. No DOM here, so it runs in tests with a real terminal.
 */
import {
  applyScreenFrame,
  type ScreenFrame,
} from "../../../../src/remote/remoteScreen.ts";
import { aboveRange } from "./layout.ts";

/** What the copy needs of a terminal: xterm's is one. */
export interface CopyTerm {
  buffer: { active: { baseY: number } };
  reset: () => void;
  resize: (cols: number, rows: number) => void;
  write: (data: Uint8Array, done?: () => void) => void;
}

/** The part of xterm's serialize addon that reads lines back as text. */
export interface LineReader {
  serialize: (options: {
    excludeAltBuffer: boolean;
    excludeModes: boolean;
    range: { end: number; start: number };
  }) => string;
}

/**
 * Give the copy a frame the screen took, drawn as the screen draws it;
 * `drawn` runs once it is in. A whole screen replaces everything the copy
 * held: what it had was drawn at another size, or isn't what the computer
 * shows any more, and kept, it would show above the screen again (Claude
 * Code's header, twice). From there only lines that scroll past count.
 */
export function copyFrame(
  copy: CopyTerm,
  frame: ScreenFrame,
  drawn: () => void
): void {
  applyScreenFrame(
    {
      reset: () => copy.reset(),
      resize: (cols, rows) => copy.resize(cols, rows),
      write: (bytes) => copy.write(bytes, drawn),
    },
    frame
  );
}

/**
 * Fill the copy with the newest earlier output (raw bytes), drawn at the
 * screen's size, `cols` × `rows`; `drawn` runs once it is in.
 */
export function copyEarlier(
  copy: CopyTerm,
  earlier: { bytes: Uint8Array; cols: number; rows: number },
  drawn: () => void
): void {
  copy.reset();
  copy.resize(earlier.cols, earlier.rows);
  copy.write(earlier.bytes, drawn);
}

/**
 * What `room` free rows above the screen show: the newest lines that
 * scrolled past the copy's screen, bottom-aligned so the newest sits just
 * above the screen.
 */
export function aboveText(
  copy: CopyTerm,
  reader: LineReader,
  room: number
): string {
  const range = aboveRange(copy.buffer.active.baseY, room);
  const lines = range
    ? reader.serialize({ excludeAltBuffer: true, excludeModes: true, range })
    : "";
  const count = range ? range.end - range.start + 1 : 0;
  return `${"\r\n".repeat(Math.max(0, room - count))}${lines}`;
}
