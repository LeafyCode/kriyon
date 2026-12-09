/**
 * How the phone's terminal page lays a computer's screen out: its fonts
 * and its width. Shared by the page (page.ts) and the script that builds it
 * (scripts/terminal-page.mjs), so both say the same.
 */
import protocol from "../../../../src/remote/fixtures/protocol.json" with {
  type: "json",
};

/**
 * The fallback font for the symbols no font on an Android phone has (Claude
 * Code's "⏵⏵", U+23F5, drew as boxes): Noto Sans Symbols 2's Miscellaneous
 * Technical block, assets/fonts/NotoSansSymbols2-Technical.woff (SIL Open
 * Font License, beside it). Made with fontTools from @fontsource's
 * noto-sans-symbols-2 5.3.0 "symbols" file:
 * `pyftsubset … --unicodes=U+2300-23FF --flavor=woff --layout-features=''
 * --no-hinting --desubroutinize`.
 */
export const SYMBOLS_FONT = "Kriyon Symbols";

/** The characters the fallback font has, and is used for. */
export const SYMBOLS_RANGE = "U+2300-23FF";

/** The terminal's fonts: the phone's own monospace first, then the symbols. */
export const TERMINAL_FONT = `Menlo, monospace, "${SYMBOLS_FONT}"`;

/**
 * The CSS width of the box the terminal sits in. The screen keeps the
 * computer's columns, so on a phone it is often wider than the view: the
 * box then takes the screen's width and the page scrolls sideways to its
 * last column. Otherwise the box fills the view.
 */
export function boxWidth(screenWidth: number, viewWidth: number): string {
  return screenWidth > viewWidth ? `${Math.ceil(screenWidth)}px` : "100%";
}

/**
 * The fewest columns a computer takes for a session (ADR-0063): Rust's
 * `MIN_REMOTE_COLS`, read from the fixture a Rust test keeps equal to it,
 * never written out again here.
 */
export const LEAST_COLS: number = protocol.minRemoteCols;

/**
 * This phone's own terminal size: the cells that fit its view, in columns
 * and rows, at least {@link LEAST_COLS} columns (a narrower phone scrolls
 * sideways to the rest). `null` until a cell has been measured.
 */
export function fitSize(
  viewWidth: number,
  viewHeight: number,
  cellWidth: number,
  cellHeight: number
): { cols: number; rows: number } | null {
  if (cellWidth <= 0 || cellHeight <= 0) {
    return null;
  }
  return {
    cols: Math.max(LEAST_COLS, Math.floor(viewWidth / cellWidth)),
    rows: Math.max(1, Math.floor(viewHeight / cellHeight)),
  };
}

/** The terminal's own font size, in px, and the smallest fit goes to. */
export const TERMINAL_FONT_PX = 12;
export const LEAST_FONT_PX = 6;

/**
 * Fit to width: the font size at which `cols` columns fill `viewWidth`,
 * from `cellPerPx`, a cell's width per px of font. Never above the
 * terminal's own size, never below what can still be read; rounded down
 * to a tenth so the columns stay inside the view.
 */
export function fitFont(
  viewWidth: number,
  cols: number,
  cellPerPx: number
): number {
  if (cellPerPx <= 0 || cols <= 0) {
    return TERMINAL_FONT_PX;
  }
  const size = Math.floor((viewWidth / (cols * cellPerPx)) * 10) / 10;
  return Math.min(TERMINAL_FONT_PX, Math.max(LEAST_FONT_PX, size));
}

/**
 * The whole rows free above a computer's screen in the phone's view: its
 * screen, fit to the phone's width, is often shorter than the view while the
 * phone only watches (it shows the computer's size, ADR-0063). The newest
 * earlier output fills them. `screenHeight` is the screen's height in px,
 * `rows` its rows; 0 when not measured or no shorter than the view.
 */
export function roomRows(
  viewHeight: number,
  screenHeight: number,
  rows: number
): number {
  if (screenHeight <= 0 || rows <= 0) {
    return 0;
  }
  return Math.max(
    0,
    Math.floor((viewHeight - screenHeight) / (screenHeight / rows))
  );
}

/**
 * Which earlier lines fill `room` free rows: the newest of the `scrolled`
 * lines that scrolled past the screen (xterm's buffer lines 0 to
 * `scrolled - 1`, its `baseY`), as an inclusive range; `null` for none.
 */
export function aboveRange(
  scrolled: number,
  room: number
): { end: number; start: number } | null {
  if (scrolled <= 0 || room <= 0) {
    return null;
  }
  return { end: scrolled - 1, start: Math.max(0, scrolled - room) };
}
