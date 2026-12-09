/**
 * How the terminal page makes its terminals (page.ts). No DOM here, so it
 * runs in tests.
 */
import type { ITerminalOptions } from "@xterm/xterm";
import { terminalTheme } from "../../../../src/theme/terminalTheme.ts";
import { steel } from "../../../../src/theme/themes/steel.ts";
import { TERMINAL_FONT, TERMINAL_FONT_PX } from "./layout.ts";

/** A terminal's options: the computer's font and widths. */
export function terminalOptions(options: {
  cursor: boolean;
  scrollback: number;
}): ITerminalOptions {
  return {
    // The proposed API, for the Unicode 11 widths the page sets.
    allowProposedApi: true,
    convertEol: false,
    // Only the screen shows where the computer's cursor is.
    cursorInactiveStyle: options.cursor ? "outline" : "none",
    disableStdin: true,
    fontFamily: TERMINAL_FONT,
    fontSize: TERMINAL_FONT_PX,
    // Output can name any address as a link (OSC 8), and it comes from
    // whatever runs in the session. Left to xterm, a tap would ask and then
    // open it; here a tap does nothing.
    linkHandler: { activate: () => undefined },
    scrollback: options.scrollback,
    theme: terminalTheme(steel),
  };
}
