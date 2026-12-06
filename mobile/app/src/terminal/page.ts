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
  boxWidth,
  fitFont,
  fitSize,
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

const term = new Terminal({
  // The proposed API, for the Unicode 11 widths below.
  allowProposedApi: true,
  convertEol: false,
  disableStdin: true,
  fontFamily: TERMINAL_FONT,
  fontSize: TERMINAL_FONT_PX,
  scrollback: 1000,
  theme: terminalTheme(steel),
});
// Character widths as the computer's terminal measures them (Unicode 11),
// so wide symbols and emoji land in the same columns.
term.loadAddon(new Unicode11Addon());
term.unicode.activeVersion = "11";
const host = document.getElementById("terminal");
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
    if (note) {
      post({ note, type: "note" });
    }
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
    // The page's own sheet paints these three; all follow the theme.
    const background = colors.background ?? "";
    for (const box of [document.documentElement, document.body, host]) {
      if (box) {
        box.style.background = background;
      }
    }
  },
};

post({ type: "ready" });
