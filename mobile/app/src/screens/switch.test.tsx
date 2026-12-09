/**
 * Switching a session between Readable and Terminal answers the tap at
 * once: a view that is only shown or hidden isn't drawn again (a long
 * conversation is hundreds of entries, and drawing them all held up the
 * tap for most of a second on a real phone).
 */
import { beforeEach, expect, jest, test } from "@jest/globals";
import { fireEvent, render, screen } from "@testing-library/react-native";
import type { HostSummary } from "../../../../src/remote/hostSummary.ts";
import { usePhone } from "../state/phone.ts";
import { SessionScreen } from "./SessionScreen.tsx";

const drawn = { readable: 0, terminal: 0 };
jest.mock("./ReadableView.tsx", () => ({
  ReadableView: () => {
    drawn.readable += 1;
    return null;
  },
}));
jest.mock("./TerminalView.tsx", () => ({
  TerminalView: () => {
    drawn.terminal += 1;
    return null;
  },
}));
jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: {
    addListener: jest.fn(() => ({ remove: jest.fn() })),
    setView: jest.fn(() => Promise.resolve()),
    wake: jest.fn(),
  },
}));

const MAC = "ab".repeat(32);
const HOST: HostSummary = {
  hostId: MAC,
  hostName: "Mac",
  link: "connected",
  mayStart: false,
  projects: [],
  refused: null,
  role: "viewer",
  sessions: [
    {
      dialogOpen: false,
      id: "s1",
      lastChangeMs: 0,
      mayType: false,
      needsYou: false,
      projectId: "p",
      standing: "running",
      status: "running",
      title: "Fix the login",
      typing: "host",
    },
  ],
};

beforeEach(() => {
  drawn.readable = 0;
  drawn.terminal = 0;
  usePhone.setState({ states: { [MAC]: HOST } });
});

test("switching views draws neither view again, only shows and hides them", async () => {
  await render(<SessionScreen hostId={MAC} sessionId="s1" />);
  await fireEvent.press(screen.getByRole("tab", { name: "Terminal" }));
  await fireEvent.press(screen.getByRole("tab", { name: "Readable" }));
  const { readable, terminal } = drawn;
  await fireEvent.press(screen.getByRole("tab", { name: "Terminal" }));
  await fireEvent.press(screen.getByRole("tab", { name: "Readable" }));
  expect(drawn.readable).toBe(readable);
  // The terminal learns it is shown or hidden (its screen stream follows),
  // so it is drawn once per switch, and nothing more.
  expect(drawn.terminal - terminal).toBeLessThanOrEqual(2);
  expect(screen.getByRole("tab", { name: "Readable" })).toBeSelected();
});
