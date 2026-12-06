import { expect, test } from "@jest/globals";
import { Terminal } from "@xterm/xterm";
import { terminalOptions } from "./options.ts";

test("a link in the output does nothing when tapped", async () => {
  // Output can name any address as a link (OSC 8), and it comes from
  // whatever runs in the session: xterm's own handler would ask, then open
  // it. The page's terminals are made with one that does nothing.
  const options = terminalOptions({ cursor: true, scrollback: 10 });
  const term = new Terminal(options);
  await new Promise<void>((done) =>
    term.write("\u001b]8;;intent://evil.test\u0007tap me\u001b]8;;\u0007", done)
  );
  expect(term.options.linkHandler).toBe(options.linkHandler);
  const tap = {} as MouseEvent;
  const range = { end: { x: 6, y: 1 }, start: { x: 1, y: 1 } };
  expect(
    options.linkHandler?.activate(tap, "intent://evil.test", range)
  ).toBeUndefined();
});

test("only the screen shows where the computer's cursor is; nothing takes typing", () => {
  expect(terminalOptions({ cursor: true, scrollback: 10 })).toMatchObject({
    cursorInactiveStyle: "outline",
    disableStdin: true,
    scrollback: 10,
  });
  expect(
    terminalOptions({ cursor: false, scrollback: 0 }).cursorInactiveStyle
  ).toBe("none");
});
