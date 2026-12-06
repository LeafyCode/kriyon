/**
 * The terminal page inside the phone's web view: xterm.js, the same
 * terminal as the desktop, drawing a session's stream with the desktop's
 * own code (remote/remoteScreen.ts) and terminal colours. Built into one
 * HTML string by scripts/terminal-page.mjs; never imported by the app.
 *
 * The app talks to it through `window.kriyon` (frames as base64, the
 * theme's terminal colours, fit to width or not; or, in its own page, a
 * session's earlier output); it answers through React Native's message channel (a note to show,
 * ready, the phone's own size). It never takes typing: the app's own field
 * and keys do.
 */
import { SerializeAddon } from "@xterm/addon-serialize";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import type { ITheme } from "@xterm/xterm";
import { Terminal } from "@xterm/xterm";
import {
  applyScreenFrame,
  decodeScreenFrame,
} from "../../../../src/remote/remoteScreen.ts";
import { terminalTheme } from "../../../../src/theme/terminalTheme.ts";
import { steel } from "../../../../src/theme/themes/steel.ts";
import {
  aboveRange,
  boxWidth,
  fitFont,
  fitSize,
  roomRows,
  TERMINAL_FONT,
  TERMINAL_FONT_PX,
} from "./layout.ts";
import type { PageMessage } from "./protocol.ts";

declare global {
  interface Window {
    kriyon: {
      /** Fit to width: the font shrinks until the computer's columns fit
       *  the phone (down to 6 px), or stays at 12 px and scrolls sideways. */
      fit: (on: boolean) => void;
      frame: (base64: string) => void;
      /** The newest part of a session's earlier output, raw bytes as
       *  base64: its last lines fill the rows free above the screen. */
      earlier: (base64: string) => void;
      /** Show a session's earlier output instead of its screen: raw bytes
       *  as base64, drawn `cols` wide in a terminal as tall as the view,
       *  which scrolls (by touch too) through every line, newest at the
       *  bottom. Says "drawn" once it is. */
      history: (cols: number, base64: string) => void;
      /** The terminal colours of the phone's theme, as JSON (xterm's
       *  ITheme, with the screen's background). */
      theme: (palette: string) => void;
    };
    ReactNativeWebView?: { postMessage: (message: string) => void };
  }
}

/**
 * The most lines of earlier output kept: more than the computer's 4 MB
 * holds, so "Show all" shows all of it. Only the lines in view are drawn.
 */
const HISTORY_LINES = 200_000;

function post(message: PageMessage): void {
  window.ReactNativeWebView?.postMessage(JSON.stringify(message));
}

function fromBase64(base64: string): Uint8Array {
  const text = atob(base64);
  const bytes = new Uint8Array(text.length);
  for (let at = 0; at < text.length; at += 1) {
    bytes[at] = text.charCodeAt(at);
  }
  return bytes;
}

/** A terminal as the page makes them: the computer's font and widths. */
function makeTerminal(options: {
  cursor: boolean;
  scrollback: number;
}): Terminal {
  const made = new Terminal({
    // The proposed API, for the Unicode 11 widths below.
    allowProposedApi: true,
    convertEol: false,
    // Only the screen shows where the computer's cursor is.
    cursorInactiveStyle: options.cursor ? "outline" : "none",
    disableStdin: true,
    fontFamily: TERMINAL_FONT,
    fontSize: TERMINAL_FONT_PX,
    scrollback: options.scrollback,
    theme: terminalTheme(steel),
  });
  // Character widths as the computer's terminal measures them (Unicode 11),
  // so wide symbols and emoji land in the same columns.
  made.loadAddon(new Unicode11Addon());
  made.unicode.activeVersion = "11";
  return made;
}

/** Lines of earlier output kept to fill the rows above the screen. */
const ABOVE_LINES = 500;

/**
 * The rows free above the computer's screen, while the phone only watches
 * and the screen is shorter than the view: the newest earlier output, so
 * the view is one full terminal. Read from `copy`, a terminal never shown
 * that takes the earlier output and then the same output as the screen:
 * the lines that scrolled past its screen are the ones above.
 */
const above = makeTerminal({ cursor: false, scrollback: 0 });
const copy = makeTerminal({ cursor: false, scrollback: ABOVE_LINES });
const serializer = new SerializeAddon();
copy.loadAddon(serializer);
/** The rows free above the screen, as last measured. */
let room = 0;

const term = makeTerminal({ cursor: true, scrollback: 1000 });
const host = document.getElementById("terminal");
const aboveBox = document.getElementById("above");
if (aboveBox) {
  above.open(aboveBox);
  above.textarea?.setAttribute("aria-hidden", "true");
  above.textarea?.setAttribute("tabindex", "-1");
}

/**
 * Measure the rows free above the screen (`screenHeight` px tall in a view
 * `viewHeight` tall), tell the app when they change, and fill them.
 */
function followRoom(viewHeight: number, screenHeight: number, width: string) {
  const free = history ? 0 : roomRows(viewHeight, screenHeight, term.rows);
  if (free !== room) {
    room = free;
    post({ rows: room, type: "room" });
  }
  if (aboveBox && aboveBox.style.width !== width) {
    aboveBox.style.width = width;
  }
  drawAbove();
}

/** Draw the newest earlier lines into the rows free above the screen. */
let drawing = false;
function drawAbove(): void {
  if (drawing) {
    return;
  }
  drawing = true;
  requestAnimationFrame(() => {
    drawing = false;
    const shown = history ? 0 : room;
    if (aboveBox) {
      aboveBox.style.display = shown > 0 ? "block" : "none";
    }
    if (shown <= 0) {
      return;
    }
    if (above.cols !== term.cols || above.rows !== shown) {
      above.resize(term.cols, shown);
    }
    above.options.fontSize = term.options.fontSize;
    const range = aboveRange(copy.buffer.active.baseY, shown);
    const lines = range
      ? serializer.serialize({
          excludeAltBuffer: true,
          excludeModes: true,
          range,
        })
      : "";
    const count = range ? range.end - range.start + 1 : 0;
    // Bottom-aligned: the newest line sits just above the screen.
    above.reset();
    above.write(`${"\r\n".repeat(Math.max(0, shown - count))}${lines}`);
  });
}
/** Whether the font shrinks to fit the computer's columns. */
let fitting = true;
/** Showing earlier output: the terminal is as tall as the view. */
let history = false;
/** Measures again (set once the screen exists). */
let refit: () => void = () => undefined;
if (host) {
  term.open(host);
  // xterm's own input field takes no typing here (the app's field does):
  // a screen reader skips it rather than read an unlabelled, dead field.
  term.textarea?.setAttribute("aria-hidden", "true");
  term.textarea?.setAttribute("tabindex", "-1");
  // The screen keeps the computer's columns: when they are wider than the
  // phone, the box widens to them and the page scrolls sideways. xterm sets
  // the screen's width as it renders, so this follows every render. The
  // same measure tells the app the phone's own size (ADR-0063).
  const screen = host.querySelector<HTMLElement>(".xterm-screen");
  // The phone's own size, the cells that fit its view, as last told.
  let told = "";
  const fit = () => {
    const box = screen?.getBoundingClientRect();
    const view = document.documentElement;
    const font = term.options.fontSize ?? TERMINAL_FONT_PX;
    // A cell's size per px of font, so fit and the phone's size both
    // measure from the terminal's own 12 px, whatever it shows at now.
    const cellWide = box ? box.width / term.cols / font : 0;
    const cellHigh = box ? box.height / term.rows / font : 0;
    const wanted = fitting
      ? fitFont(view.clientWidth, term.cols, cellWide)
      : TERMINAL_FONT_PX;
    if (cellWide > 0 && Math.abs(wanted - font) >= 0.1) {
      // Renders again, and comes back here at the new size.
      term.options.fontSize = wanted;
      return;
    }
    if (history && cellHigh > 0) {
      // As many rows as fill the view at this font: the terminal scrolls.
      const rows = Math.max(
        1,
        Math.floor(view.clientHeight / (cellHigh * font))
      );
      if (rows !== term.rows) {
        term.resize(term.cols, rows);
        return;
      }
    }
    const width = boxWidth(box?.width ?? 0, view.clientWidth);
    if (host.style.width !== width) {
      host.style.width = width;
    }
    followRoom(view.clientHeight, box?.height ?? 0, width);
    const size = box
      ? fitSize(
          view.clientWidth,
          view.clientHeight,
          cellWide * TERMINAL_FONT_PX,
          cellHigh * TERMINAL_FONT_PX
        )
      : null;
    const said = size ? `${size.cols}x${size.rows}` : "";
    if (size && said !== told) {
      told = said;
      post({ ...size, type: "size" });
    }
  };
  term.onRender(fit);
  // The keyboard coming up or going changes the view's height.
  window.addEventListener("resize", fit);
  refit = fit;
}

window.kriyon = {
  frame: (base64) => {
    const frame = decodeScreenFrame(fromBase64(base64));
    if (!frame) {
      return;
    }
    const note = applyScreenFrame(
      {
        reset: () => term.reset(),
        resize: (cols, rows) => term.resize(cols, rows),
        write: (bytes) => term.write(bytes),
      },
      frame
    );
    // The copy takes the same output, so what scrolls past the screen
    // scrolls past it too; a whole screen only sets its size (its lines
    // are on the screen already, and its earlier lines stay).
    if (frame.kind === "output") {
      copy.write(frame.bytes, drawAbove);
    } else if (frame.kind === "screen") {
      copy.resize(frame.cols, frame.rows);
      drawAbove();
    }
    if (note) {
      post({ note, type: "note" });
    }
  },
  earlier: (base64) => {
    copy.reset();
    copy.resize(term.cols, term.rows);
    copy.write(fromBase64(base64), drawAbove);
  },
  fit: (on) => {
    fitting = on;
    refit();
  },
  history: (cols, base64) => {
    history = true;
    term.options.scrollback = HISTORY_LINES;
    term.reset();
    term.resize(cols, term.rows);
    refit();
    term.write(fromBase64(base64), () => {
      term.scrollToBottom();
      post({ type: "drawn" });
    });
  },
  theme: (palette) => {
    const colors = JSON.parse(palette) as ITheme;
    term.options.theme = colors;
    above.options.theme = colors;
    // The page's own sheet paints these three; all follow the theme.
    const background = colors.background ?? "";
    for (const box of [
      document.documentElement,
      document.body,
      host,
      aboveBox,
    ]) {
      if (box) {
        box.style.background = background;
      }
    }
  },
};

post({ type: "ready" });
