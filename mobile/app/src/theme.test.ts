import { expect, jest, test } from "@jest/globals";
import { THEMES } from "../../../src/theme/themes/index.ts";
import {
  contrast,
  dark,
  LOOKS,
  light,
  lookFor,
  TEXT_ON,
  type Tokens,
} from "./theme.ts";

jest.mock("../modules/kriyon-native/index.ts", () => ({ KriyonNative: {} }));

/** The text pairs in `t` that read below 4.5:1. */
function lowIn(t: Tokens) {
  return TEXT_ON.map(([fg, bg]) => ({
    pair: `${fg} on ${bg}`,
    ratio: Math.round(contrast(t[fg], t[bg]) * 100) / 100,
  })).filter(({ ratio }) => ratio < 4.5);
}

test.each([
  ["dark", dark],
  ["light", light],
])("every text in %s mode is readable: contrast of at least 4.5:1", (_, t) => {
  expect(lowIn(t)).toEqual([]);
});

test.each(THEMES.map((theme) => [theme.label, theme.id] as const))(
  "every text in the %s theme is readable on the phone",
  (_, id) => {
    expect(lowIn(lookFor(id, "dark").tokens)).toEqual([]);
  }
);

test("the phone offers every desktop theme, Match phone first", () => {
  expect(LOOKS[0]).toEqual({ id: null, label: "Match phone" });
  expect(LOOKS.slice(1).map((look) => look.id)).toEqual(
    THEMES.map((theme) => theme.id)
  );
});

test("Match phone keeps the phone's light or dark Steel; a theme sets its own", () => {
  expect(lookFor(null, "light")).toEqual({ mode: "light", tokens: light });
  expect(lookFor(null, "dark")).toEqual({ mode: "dark", tokens: dark });
  expect(lookFor("steel", "light")).toEqual({ mode: "dark", tokens: dark });
  expect(lookFor("steel-light", "dark")).toEqual({
    mode: "light",
    tokens: light,
  });
  const dracula = lookFor("dracula", "light");
  expect(dracula.mode).toBe("dark");
  expect(dracula.tokens.accent).toBe("#bd93f9");
  expect(dracula.tokens.bg).toBe("#282a36");
});

test("a theme the phone doesn't know reads as Match phone", () => {
  expect(lookFor("gone", "light")).toEqual({ mode: "light", tokens: light });
});
