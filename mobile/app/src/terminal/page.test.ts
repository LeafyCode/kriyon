import { expect, test } from "@jest/globals";
import {
  aboveRange,
  boxWidth,
  fitFont,
  fitSize,
  roomRows,
  SYMBOLS_FONT,
  SYMBOLS_RANGE,
  TERMINAL_FONT,
} from "./layout.ts";
import { TERMINAL_PAGE } from "./page.generated.ts";
import { readPageMessage } from "./protocol.ts";

/** An embedded font face: its family, its WOFF bytes, its characters. */
const FONT_FACE =
  /@font-face\{font-family:"([^"]+)";src:url\(data:font\/woff;base64,([A-Za-z0-9+/=]+)\) format\("woff"\);unicode-range:([^;]+);\}/;

test("the page carries a fallback font for the symbols Android's fonts lack", () => {
  // Seen on the Android emulator: Claude Code's "⏵⏵ auto mode on" drew
  // two empty boxes, as no font on the phone has U+23F5.
  // The font's own bytes are inside the page: it loads with no network.
  const face = TERMINAL_PAGE.match(FONT_FACE);
  expect(face?.[1]).toBe(SYMBOLS_FONT);
  expect(face?.[2].length).toBeGreaterThan(1000);
  expect(face?.[3]).toBe(SYMBOLS_RANGE);
});

test("the terminal's font falls back to the symbols font after the phone's own", () => {
  const families = TERMINAL_FONT.split(",").map((one) => one.trim());
  expect(families.at(-1)).toBe(`"${SYMBOLS_FONT}"`);
  expect(families.indexOf("monospace")).toBeLessThan(families.length - 1);
});

test("a screen wider than the phone widens the box, so the page scrolls to its last column", () => {
  // Seen on the Android emulator: a 120-column screen from a computer was
  // cut at the phone's right edge, with no way to see the rest.
  expect(boxWidth(864.4, 412)).toBe("865px");
  expect(boxWidth(300, 412)).toBe("100%");
  expect(TERMINAL_PAGE).toContain("body{overflow-x:auto;");
});

test("the phone's own size is what fits its view, at least the computer's 80 columns", () => {
  // 7.2 × 15 px cells in a 412 × 600 view: 57 columns fit, 40 rows.
  expect(fitSize(412, 600, 7.2, 15)).toEqual({ cols: 80, rows: 40 });
  // A wide view (a tablet): its own columns.
  expect(fitSize(1000, 600, 7.2, 15)).toEqual({ cols: 138, rows: 40 });
  // Not measured yet: no size.
  expect(fitSize(412, 600, 0, 15)).toBeNull();
});

test("the page's size message reads back, and a bad one doesn't", () => {
  expect(readPageMessage('{"type":"size","cols":80,"rows":40}')).toEqual({
    cols: 80,
    rows: 40,
    type: "size",
  });
  expect(readPageMessage('{"type":"size","cols":"80","rows":40}')).toBeNull();
  expect(readPageMessage('{"type":"size","cols":80}')).toBeNull();
});

test("fit to width shrinks the font until the computer's columns fit, never below 6 px or above 12", () => {
  // A cell is 0.6 of the font wide: 100 columns at 12 px is 720 px.
  expect(fitFont(360, 100, 0.6)).toBe(6);
  expect(fitFont(390, 80, 0.6)).toBeCloseTo(8.1, 1);
  expect(fitFont(1000, 80, 0.6)).toBe(12);
  expect(fitFont(390, 300, 0.6)).toBe(6);
  expect(fitFont(390, 80, 0)).toBe(12);
});

test("the page says when it has drawn earlier output", () => {
  expect(readPageMessage('{"type":"drawn"}')).toEqual({ type: "drawn" });
});

test("a computer's screen shorter than the view leaves whole rows free above it", () => {
  // Seen on a real phone: an 80 × 24 screen fit to width took half the
  // view, the rest empty. 24 rows of 10 px in a 600 px view: 36 free.
  expect(roomRows(600, 240, 24)).toBe(36);
  expect(roomRows(605, 240, 24)).toBe(36);
  // As tall as the view, or taller (the phone's own size): none.
  expect(roomRows(600, 600, 60)).toBe(0);
  expect(roomRows(600, 700, 70)).toBe(0);
  // Not measured yet: none.
  expect(roomRows(600, 0, 24)).toBe(0);
});

test("the free rows show the newest earlier lines, those just above the screen", () => {
  // 100 lines scrolled past (0 to 99), room for 36: lines 64 to 99.
  expect(aboveRange(100, 36)).toEqual({ end: 99, start: 64 });
  // Fewer than the room: all of them.
  expect(aboveRange(10, 36)).toEqual({ end: 9, start: 0 });
  // Nothing scrolled past, or no room: nothing to show.
  expect(aboveRange(0, 36)).toBeNull();
  expect(aboveRange(100, 0)).toBeNull();
});

test("the page says how many rows are free above the screen", () => {
  expect(readPageMessage('{"type":"room","rows":36}')).toEqual({
    rows: 36,
    type: "room",
  });
  expect(readPageMessage('{"type":"room","rows":"36"}')).toBeNull();
});
