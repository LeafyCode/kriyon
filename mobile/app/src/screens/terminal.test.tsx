import { beforeEach, expect, jest, test } from "@jest/globals";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react-native";
import type { HostSummary } from "../../../../src/remote/hostSummary.ts";
import {
  KriyonNative,
  type ScreenFrameEvent,
} from "../../modules/kriyon-native/index.ts";
import { usePhone } from "../state/phone.ts";
import { TerminalView } from "./TerminalView.tsx";

const injected: string[] = [];
let pageProps: {
  onContentProcessDidTerminate: () => void;
  onMessage: (event: { nativeEvent: { data: string } }) => void;
  onRenderProcessGone: () => void;
  onShouldStartLoadWithRequest: (request: { url: string }) => boolean;
  originWhitelist: string[];
  setSupportMultipleWindows: boolean;
};
/** Pages made so far, and how often one was told to load again. */
const pages = { made: 0, reloads: 0 };

jest.mock("react-native-webview", () => {
  const React = jest.requireActual<typeof import("react")>("react");
  const { View } =
    jest.requireActual<typeof import("react-native")>("react-native");
  return {
    WebView: React.forwardRef((props: typeof pageProps, ref) => {
      pageProps = props;
      React.useImperativeHandle(ref, () => ({
        injectJavaScript: (code: string) => injected.push(code),
        reload: () => {
          pages.reloads += 1;
        },
      }));
      React.useEffect(() => {
        pages.made += 1;
      }, []);
      return <View testID="terminal-page" />;
    }),
  };
});

jest.mock("../terminal/page.generated.ts", () => ({
  TERMINAL_PAGE: "<html/>",
}));

const frameListeners: ((event: ScreenFrameEvent) => void)[] = [];

jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: {
    addListener: jest.fn((_name: string, listener: never) => {
      frameListeners.push(listener);
      return { remove: jest.fn() };
    }),
    compose: jest.fn(() => Promise.resolve()),
    earlierOutput: jest.fn(() => Promise.resolve('{"cols":80,"bytes":""}')),
    giveBack: jest.fn(() => Promise.resolve()),
    input: jest.fn(() => Promise.resolve()),
    resize: jest.fn(() => Promise.resolve()),
    setView: jest.fn(() => Promise.resolve()),
    takeControl: jest.fn(() => Promise.resolve()),
  },
}));

const native = jest.mocked(KriyonNative);
const MAC = "ab".repeat(32);
const EARLIER_WAITING = /earlier output/;

/**
 * A summary as Rust would send it: `typing` is who typed last, a hint;
 * `mayType` is Rust's word, a connected Controller (ADR-0063).
 */
const state = (
  over: Partial<HostSummary>,
  typing: "you" | "host" | "other",
  mayType = (over.link ?? "connected") === "connected" &&
    (over.role ?? "controller") === "controller"
): HostSummary => {
  const summary: HostSummary = {
    hostId: MAC,
    hostName: "Mac",
    link: "connected",
    mayStart: false,
    projects: [],
    refused: null,
    role: "controller",
    sessions: [],
    ...over,
  };
  return {
    ...summary,
    sessions: over.sessions ?? [
      {
        dialogOpen: false,
        id: "s1",
        lastChangeMs: 0,
        mayType,
        needsYou: false,
        projectId: "p",
        standing: "running",
        status: "running",
        title: "Fix the build",
        typing,
      },
    ],
  };
};

/** The page says it is ready, as the real one does once loaded. */
async function pageReady() {
  await act(() =>
    pageProps.onMessage({ nativeEvent: { data: '{"type":"ready"}' } })
  );
}

beforeEach(() => {
  jest.clearAllMocks();
  injected.length = 0;
  frameListeners.length = 0;
  pages.made = 0;
  pages.reloads = 0;
  usePhone.setState(usePhone.getInitialState());
  // The session is open, as its session screen leaves it for the terminal.
  usePhone.setState({
    views: { [`${MAC}/s1`]: { entries: false, screenFor: [], shown: true } },
  });
});

test("the session's screen comes on in Rust, and its frames reach the page once it is ready", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  const view = await render(<TerminalView hostId={MAC} sessionId="s1" />);
  expect(native.setView).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    expect.any(Number),
    true,
    "fresh",
    false
  );
  await act(() => {
    for (const listener of frameListeners) {
      listener({
        frame: new Uint8Array([0, 104, 105]),
        hostId: MAC,
        sessionId: "s1",
      });
      // Another session's frame is not this page's.
      listener({ frame: new Uint8Array([0, 1]), hostId: MAC, sessionId: "s2" });
    }
  });
  expect(injected.some((code) => code.includes("AGhp"))).toBe(false);
  await pageReady();
  expect(
    injected.some((code) => code.includes('window.kriyon.frame("AGhp")'))
  ).toBe(true);
  expect(injected.some((code) => code.includes("AAE"))).toBe(false);
  await view.unmount();
  // Its screen goes off; the session stays open (its screen's owner's).
  expect(native.setView).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    expect.any(Number),
    true,
    "off",
    false
  );
});

test("until its first screen comes, the terminal says it is getting it", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  expect(
    screen.getByRole("progressbar", { name: "Getting the screen" })
  ).toBeOnTheScreen();
  await act(() => {
    for (const listener of frameListeners) {
      listener({
        frame: new Uint8Array([1, 0, 80, 0, 24, 0]),
        hostId: MAC,
        sessionId: "s1",
      });
    }
  });
  expect(screen.queryByRole("progressbar")).toBeNull();
});

test("a Controller types at once: there is no control to take or give back", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  expect(screen.getByLabelText("Type into the terminal")).toBeOnTheScreen();
  expect(screen.getByLabelText("Keys")).toBeOnTheScreen();
  expect(screen.queryByRole("button", { name: "Take control" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Give back" })).toBeNull();
  expect(screen.queryByText("Watching.")).toBeNull();
});

test("who typed last shows as a hint, never a lock", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  expect(
    screen.getByText("Someone typed last on that computer.")
  ).toBeOnTheScreen();
  await act(() => usePhone.getState().hostChanged(state({}, "other")));
  expect(screen.getByText("Another device typed last.")).toBeOnTheScreen();
  await act(() => usePhone.getState().hostChanged(state({}, "you")));
  expect(screen.queryByText("Another device typed last.")).toBeNull();
  expect(screen.getByLabelText("Type into the terminal")).toBeOnTheScreen();
});

test("a line the computer won't take as a message goes as typed keys, UTF-8, with its Enter", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "you") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.changeText(
    screen.getByLabelText("Type into the terminal"),
    "é"
  );
  await fireEvent.press(screen.getByRole("button", { name: "Enter" }));
  expect(native.input).toHaveBeenCalledWith(
    MAC,
    "s1",
    new Uint8Array([0xc3, 0xa9, 13])
  );
  expect(native.compose).not.toHaveBeenCalled();
  expect(screen.getByLabelText("Type into the terminal").props.value).toBe("");
});

test("the extra keys send a terminal's keys, and ctrl makes the next letter a control key", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "you") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.press(screen.getByRole("button", { name: "Escape" }));
  expect(native.input).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    new Uint8Array([27])
  );
  await fireEvent.press(screen.getByRole("button", { name: "Up" }));
  expect(native.input).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    new TextEncoder().encode("\u001b[A")
  );
  await fireEvent.press(screen.getByRole("switch", { name: "Control" }));
  await fireEvent.changeText(
    screen.getByLabelText("Type into the terminal"),
    "c"
  );
  await fireEvent.press(screen.getByRole("button", { name: "Enter" }));
  expect(native.input).toHaveBeenLastCalledWith(MAC, "s1", new Uint8Array([3]));
  // Ctrl lets go after one key.
  expect(
    screen.getByRole("switch", { name: "Control" }).props.accessibilityState
  ).toMatchObject({ checked: false });
});

test("a lost link says so and typing is off", async () => {
  usePhone.setState({
    states: { [MAC]: state({ link: "lost" }, "you", false) },
  });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  expect(
    screen.getByText("Disconnected, reconnecting. Typing is off.")
  ).toBeOnTheScreen();
  expect(screen.queryByLabelText("Type into the terminal")).toBeNull();
});

test("the page is told the theme, and again when it loads again", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "you") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await act(() => Promise.resolve());
  expect(injected.some((code) => code.startsWith("window.kriyon.theme("))).toBe(
    true
  );
  expect(native.setView).toHaveBeenCalledTimes(1);
  injected.length = 0;
  // iOS ended the page's process; it loaded again: a fresh screen, on the
  // same open session.
  await pageReady();
  await act(() => Promise.resolve());
  expect(native.setView).toHaveBeenCalledTimes(2);
  expect(native.setView).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    expect.any(Number),
    true,
    "fresh",
    false
  );
  expect(injected.some((code) => code.startsWith("window.kriyon.theme("))).toBe(
    true
  );
});

test("the page takes the chosen theme's terminal colours, and fit to width, on by default", async () => {
  usePhone.setState({ look: "dracula", states: { [MAC]: state({}, "you") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await act(() => Promise.resolve());
  const told = injected.find((code) => code.startsWith("window.kriyon.theme("));
  expect(told).toContain("#282a36");
  expect(told).toContain("window.kriyon.fit(true)");
  injected.length = 0;
  await act(() => usePhone.getState().setTerminalFit(false));
  expect(
    injected.some((code) => code.includes("window.kriyon.fit(false)"))
  ).toBe(true);
});

test("a note from the stream shows in the desktop's words", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await act(() =>
    pageProps.onMessage({
      nativeEvent: { data: '{"type":"note","note":{"kind":"skipped"}}' },
    })
  );
  expect(
    screen.getByText(
      "Skipped ahead: this computer fell behind, so it shows the screen as it is now."
    )
  ).toBeOnTheScreen();
});

test("a receipt for this phone's typing goes once it may no longer type", async () => {
  // Seen on a real phone: made a Viewer, it still said its typing had
  // reached the computer, under "This phone may only watch."
  usePhone.setState({ states: { [MAC]: state({}, "you") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await act(() =>
    pageProps.onMessage({
      nativeEvent: {
        data: '{"type":"note","note":{"kind":"receipt","written":true}}',
      },
    })
  );
  expect(
    screen.getByText("Your typing reached the computer.")
  ).toBeOnTheScreen();
  await act(() =>
    usePhone.setState({ states: { [MAC]: state({ role: "viewer" }, "you") } })
  );
  expect(screen.getByText("This phone may only watch.")).toBeOnTheScreen();
  expect(screen.queryByText("Your typing reached the computer.")).toBeNull();
});

test("a Viewer may only watch", async () => {
  usePhone.setState({ states: { [MAC]: state({ role: "viewer" }, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  expect(screen.queryByLabelText("Type into the terminal")).toBeNull();
  expect(screen.getByText("This phone may only watch.")).toBeOnTheScreen();
});

test("while connecting or removed, the link's own words show and typing is off", async () => {
  usePhone.setState({
    states: { [MAC]: state({ link: "connecting" }, "host") },
  });
  const view = await render(<TerminalView hostId={MAC} sessionId="s1" />);
  expect(screen.getByText("Connecting…")).toBeOnTheScreen();
  expect(screen.queryByLabelText("Type into the terminal")).toBeNull();
  await act(() =>
    usePhone.getState().hostChanged(state({ link: "removed" }, "host"))
  );
  expect(
    screen.getByText("Removed from that computer. Pair again to use it.")
  ).toBeOnTheScreen();
  await view.unmount();
});

test("a session that is gone takes no typing", async () => {
  usePhone.setState({
    states: { [MAC]: { ...state({}, "host"), sessions: [] } },
  });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  expect(screen.queryByLabelText("Type into the terminal")).toBeNull();
});

test("frames that pile up before the page loads are dropped for a fresh screen", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await act(() => {
    for (let n = 0; n < 1000; n += 1) {
      for (const listener of frameListeners) {
        listener({
          frame: new Uint8Array([0, 65]),
          hostId: MAC,
          sessionId: "s1",
        });
      }
    }
  });
  await pageReady();
  await act(() => Promise.resolve());
  expect(
    injected.filter((code) => code.includes("frame(")).length
  ).toBeLessThan(300);
  expect(native.setView).toHaveBeenCalledTimes(2);
});

/** A summary with Claude asking `options` (none: a permission prompt). */
const asking = (options: string[], over: Partial<HostSummary> = {}) => {
  const summary = state(over, "host");
  const [one] = summary.sessions;
  return {
    ...summary,
    sessions: [
      {
        ...one,
        dialogOpen: true,
        mayCompose: false,
        question: { options, text: "Fix the failing test too?" },
      },
    ],
  };
};

test("while Claude asks, its choices answer it, each by its number key", async () => {
  usePhone.setState({ states: { [MAC]: asking(["Yes, fix it", "No"]) } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  // Free typing is off while Claude asks: the choices answer it.
  expect(screen.queryByLabelText("Type into the terminal")).toBeNull();
  expect(screen.getByText("Fix the failing test too?")).toBeOnTheScreen();
  await fireEvent.press(screen.getByRole("button", { name: "1. Yes, fix it" }));
  expect(native.input).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    new TextEncoder().encode("1")
  );
  await fireEvent.press(screen.getByRole("button", { name: "Esc" }));
  expect(native.input).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    new Uint8Array([27])
  );
});

test("a prompt whose choices aren't known is answered by arrows and Enter", async () => {
  // A number would pick a line the person can't name (in Claude's folder
  // trust prompt, 1 is "No, exit"): the highlight on screen shows instead.
  usePhone.setState({ states: { [MAC]: asking([]) } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  for (const name of ["↑", "↓", "Enter", "Esc"]) {
    expect(screen.getByRole("button", { name })).toBeOnTheScreen();
  }
  expect(screen.queryByRole("button", { name: "1" })).toBeNull();
  await fireEvent.press(screen.getByRole("button", { name: "↓" }));
  expect(native.input).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    new TextEncoder().encode("\u001b[B")
  );
});

test("a Viewer is never offered an answer", async () => {
  usePhone.setState({ states: { [MAC]: asking(["Yes"], { role: "viewer" }) } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  expect(screen.queryByRole("button", { name: "Esc" })).toBeNull();
  expect(screen.queryByRole("button", { name: "1. Yes" })).toBeNull();
});

test("a line typed with no question showing goes as one compose", async () => {
  const summary = state({}, "you");
  const [one] = summary.sessions;
  usePhone.setState({
    states: {
      [MAC]: {
        ...summary,
        sessions: one ? [{ ...one, mayCompose: true }] : [],
      },
    },
  });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.changeText(
    screen.getByLabelText("Type into the terminal"),
    "ls"
  );
  await fireEvent.press(screen.getByRole("button", { name: "Enter" }));
  expect(native.compose).toHaveBeenCalledWith(MAC, "s1", "ls");
  expect(native.input).not.toHaveBeenCalled();
});

test("a message the computer holds keeps its words in the field, and says why", async () => {
  const summary = state({}, "you");
  const [one] = summary.sessions;
  usePhone.setState({
    states: {
      [MAC]: {
        ...summary,
        sessions: one ? [{ ...one, mayCompose: true }] : [],
      },
    },
  });
  native.compose.mockRejectedValueOnce(
    new Error(
      "Someone is typing in Claude on that computer. Your message wasn't sent: send it again once they're done."
    )
  );
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  const field = screen.getByLabelText("Type into the terminal");
  await fireEvent.changeText(field, "run the tests");
  await fireEvent.press(screen.getByRole("button", { name: "Enter" }));
  expect(
    await screen.findByText(
      "Someone is typing in Claude on that computer. Your message wasn't sent: send it again once they're done."
    )
  ).toBeOnTheScreen();
  expect(screen.getByLabelText("Type into the terminal")).toHaveDisplayValue(
    "run the tests"
  );
});

test("a message the computer never answered is not put back in the field", async () => {
  // It may have reached Claude: sending the same words again could say them twice.
  const summary = state({}, "you");
  const [one] = summary.sessions;
  usePhone.setState({
    states: {
      [MAC]: {
        ...summary,
        sessions: one ? [{ ...one, mayCompose: true }] : [],
      },
    },
  });
  const words =
    "That computer didn't say whether your message arrived. Look at the session before you send it again.";
  native.compose.mockRejectedValueOnce(
    Object.assign(new Error(words), { code: "Unanswered" })
  );
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  const field = screen.getByLabelText("Type into the terminal");
  await fireEvent.changeText(field, "run the tests");
  await fireEvent.press(screen.getByRole("button", { name: "Enter" }));
  expect(await screen.findByText(words)).toBeOnTheScreen();
  expect(screen.getByLabelText("Type into the terminal")).toHaveDisplayValue(
    ""
  );
});

/** The page says what fits the phone, as the real one does once drawn. */
async function pageSize(cols: number, rows: number) {
  await act(() =>
    pageProps.onMessage({
      nativeEvent: { data: JSON.stringify({ cols, rows, type: "size" }) },
    })
  );
}

test("a Controller tells the computer the phone's own size, once for each new size", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await pageSize(80, 40);
  await pageSize(80, 40);
  expect(native.resize).toHaveBeenCalledTimes(1);
  expect(native.resize).toHaveBeenLastCalledWith(MAC, "s1", 80, 40);
  // The keyboard took half the view.
  await pageSize(80, 20);
  expect(native.resize).toHaveBeenLastCalledWith(MAC, "s1", 80, 20);
});

/** The computer's screen stream sends `frame` for the session. */
async function screenFrame(frame: number[]) {
  await act(() => {
    for (const listener of frameListeners) {
      listener({ frame: new Uint8Array(frame), hostId: MAC, sessionId: "s1" });
    }
  });
}

/** A whole screen, 80 × 24. */
const SCREEN = [1, 0, 80, 0, 24, 0];

test("a size the computer refused before its first screen is told again once the screen comes", async () => {
  // Seen: the page measured the phone before the first screen came, the
  // size was refused (no screen yet), and the session kept the computer's.
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  native.resize.mockRejectedValueOnce(new Error("no screen yet"));
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await pageSize(80, 40);
  expect(native.resize).toHaveBeenCalledTimes(1);
  await screenFrame(SCREEN);
  expect(native.resize).toHaveBeenCalledTimes(2);
  expect(native.resize).toHaveBeenLastCalledWith(MAC, "s1", 80, 40);
  // Taken this time: more screens, or output, tell nothing again.
  await screenFrame(SCREEN);
  await screenFrame([0, 104, 105]);
  expect(native.resize).toHaveBeenCalledTimes(2);
});

test("a refusal that comes after the screen it waited for is still told again", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  let refuse: (error: Error) => void = () => undefined;
  native.resize.mockReturnValueOnce(
    new Promise((_taken, no) => {
      refuse = no;
    })
  );
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await pageSize(80, 40);
  // The screen comes while the size is still on its way to being refused.
  await screenFrame(SCREEN);
  expect(native.resize).toHaveBeenCalledTimes(1);
  await act(async () => {
    refuse(new Error("no screen yet"));
    await Promise.resolve();
  });
  expect(native.resize).toHaveBeenCalledTimes(2);
});

test("a size refused with no new screen is not told again and again", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  native.resize.mockRejectedValue(new Error("not connected"));
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await screenFrame(SCREEN);
  await pageSize(80, 40);
  await act(() => Promise.resolve());
  expect(native.resize).toHaveBeenCalledTimes(1);
});

test("a Viewer never sizes the computer's session", async () => {
  usePhone.setState({ states: { [MAC]: state({ role: "viewer" }, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await pageSize(80, 40);
  expect(native.resize).not.toHaveBeenCalled();
});

test("earlier output opens over the terminal, drawn at the session's width once its page is ready", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  native.earlierOutput.mockResolvedValue('{"cols":120,"bytes":"b2sNCg=="}');
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.press(screen.getByRole("button", { name: "Earlier output" }));
  expect(native.earlierOutput).toHaveBeenCalledWith(MAC, "s1", false);
  expect(
    screen.getByRole("header", { name: "Earlier output" })
  ).toBeOnTheScreen();
  // The panel's own page, the last one drawn, says it is ready.
  await pageReady();
  expect(
    injected.some((code) =>
      code.includes('window.kriyon.history(120,"b2sNCg==")')
    )
  ).toBe(true);
  await fireEvent.press(screen.getByRole("button", { name: "Close" }));
  expect(screen.queryByRole("header", { name: "Earlier output" })).toBeNull();
});

test("the newest earlier output shows first, and all of it when asked", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  native.earlierOutput.mockResolvedValue(
    '{"cols":120,"bytes":"bmV3","older":3800000}'
  );
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.press(screen.getByRole("button", { name: "Earlier output" }));
  expect(
    await screen.findByText("The newest part. 3.8 MB older is on the computer.")
  ).toBeOnTheScreen();
  await pageReady();
  expect(
    injected.some((code) => code.includes('window.kriyon.history(120,"bmV3")'))
  ).toBe(true);
  native.earlierOutput.mockResolvedValue(
    '{"cols":120,"bytes":"YWxs","older":0}'
  );
  await fireEvent.press(screen.getByRole("button", { name: "Show all" }));
  expect(native.earlierOutput).toHaveBeenLastCalledWith(MAC, "s1", true);
  await waitFor(() =>
    expect(screen.queryByRole("button", { name: "Show all" })).toBeNull()
  );
  await pageReady();
  expect(
    injected.some((code) => code.includes('window.kriyon.history(120,"YWxs")'))
  ).toBe(true);
});

test("earlier output shows a waiting state until its page has drawn it, the whole of it too", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  native.earlierOutput.mockResolvedValue(
    '{"cols":120,"bytes":"bmV3","older":3800000}'
  );
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.press(screen.getByRole("button", { name: "Earlier output" }));
  // Asked, then drawing: never a blank panel.
  expect(
    screen.getByRole("progressbar", { name: "Getting the earlier output" })
  ).toBeOnTheScreen();
  await pageReady();
  expect(
    screen.getByRole("progressbar", { name: "Getting the earlier output" })
  ).toBeOnTheScreen();
  await act(() =>
    pageProps.onMessage({ nativeEvent: { data: '{"type":"drawn"}' } })
  );
  expect(
    screen.queryByRole("progressbar", { name: EARLIER_WAITING })
  ).toBeNull();
  // All of it: the newest part stays up, under a waiting word, until the
  // whole of it is drawn.
  let answer: (json: string) => void = () => undefined;
  native.earlierOutput.mockReturnValue(
    new Promise((resolve) => {
      answer = resolve;
    })
  );
  await fireEvent.press(screen.getByRole("button", { name: "Show all" }));
  expect(
    screen.getByRole("progressbar", { name: "Getting all the earlier output" })
  ).toBeOnTheScreen();
  await act(() => answer('{"cols":120,"bytes":"YWxs","older":0}'));
  await pageReady();
  expect(
    screen.getByRole("progressbar", { name: "Getting all the earlier output" })
  ).toBeOnTheScreen();
  await act(() =>
    pageProps.onMessage({ nativeEvent: { data: '{"type":"drawn"}' } })
  );
  expect(
    screen.queryByRole("progressbar", { name: EARLIER_WAITING })
  ).toBeNull();
});

test("the earlier output's page never sets the session's size", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "you") } });
  native.earlierOutput.mockResolvedValue('{"cols":120,"bytes":"b2sNCg=="}');
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.press(screen.getByRole("button", { name: "Earlier output" }));
  await act(() =>
    pageProps.onMessage({
      nativeEvent: { data: '{"type":"size","cols":40,"rows":200}' },
    })
  );
  expect(native.resize).not.toHaveBeenCalledWith(MAC, "s1", 40, 200);
});

test("no earlier output, or none that came, says so", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  native.earlierOutput.mockResolvedValue('{"cols":80,"bytes":""}');
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.press(screen.getByRole("button", { name: "Earlier output" }));
  expect(
    await screen.findByText(
      "Nothing earlier: the computer kept no output before this screen."
    )
  ).toBeOnTheScreen();
  await fireEvent.press(screen.getByRole("button", { name: "Close" }));
  native.earlierOutput.mockRejectedValue(
    new Error("That computer didn't send its earlier output.")
  );
  await fireEvent.press(screen.getByRole("button", { name: "Earlier output" }));
  expect(
    await screen.findByText("That computer didn't send its earlier output.")
  ).toBeOnTheScreen();
});

/** The page says how many rows are free above the computer's screen. */
async function pageRoom(rows: number) {
  await act(() =>
    pageProps.onMessage({
      nativeEvent: { data: JSON.stringify({ rows, type: "room" }) },
    })
  );
}

test("rows free above the screen fill with the newest earlier output, asked once", async () => {
  // Seen on a real phone: a watched 80 × 24 screen took half the view.
  usePhone.setState({ states: { [MAC]: state({ role: "viewer" }, "host") } });
  native.earlierOutput.mockResolvedValue('{"cols":80,"bytes":"b2sNCg=="}');
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await pageRoom(0);
  expect(native.earlierOutput).not.toHaveBeenCalled();
  await pageRoom(30);
  await pageRoom(31);
  expect(native.earlierOutput).toHaveBeenCalledTimes(1);
  expect(native.earlierOutput).toHaveBeenCalledWith(MAC, "s1", false);
  expect(
    injected.some((code) => code.includes('window.kriyon.earlier("b2sNCg==")'))
  ).toBe(true);
  // Not the Earlier output panel: nothing covers the screen.
  expect(usePhone.getState().earlier).toBeNull();
});

test("the page loads nothing but itself, and opens no window", async () => {
  // A link in the output must never leave the page: refused by the web
  // view, an address would be handed to the phone to open.
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  const load = (url: string) => pageProps.onShouldStartLoadWithRequest({ url });
  expect(load("about:blank")).toBe(true);
  for (const url of [
    "https://evil.test/",
    "http://evil.test/",
    "intent://evil.test#Intent;scheme=https;end",
    "javascript:alert(1)",
    "file:///etc/hosts",
    "about:blank#x",
    "",
  ]) {
    expect(load(url)).toBe(false);
  }
  // Every address reaches that check: none is passed on to the phone.
  expect(pageProps.originWhitelist).toEqual(["*"]);
  expect(pageProps.setSupportMultipleWindows).toBe(false);
});

test("a page whose process Android ended is made again, and gets the screen afresh", async () => {
  // Android can't use a web view again once its process is gone: reload
  // does nothing there, and the terminal stayed blank.
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  expect(pages.made).toBe(1);
  native.setView.mockClear();
  await act(() => pageProps.onRenderProcessGone());
  expect(pages.made).toBe(2);
  // Frames wait for the new page, which then asks for the whole screen.
  await screenFrame([0, 104, 105]);
  expect(injected.some((code) => code.includes("AGhp"))).toBe(false);
  await pageReady();
  expect(native.setView).toHaveBeenLastCalledWith(
    MAC,
    "s1",
    expect.any(Number),
    true,
    "fresh",
    false
  );
});

test("a page whose process iOS ended is loaded again", async () => {
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await pageReady();
  await act(() => pageProps.onContentProcessDidTerminate());
  expect(pages.reloads).toBe(1);
  expect(pages.made).toBe(1);
});

test("earlier output whose page's process ended is drawn again on a new page", async () => {
  // Its page holds up to 4 MB of output: the likeliest one to be ended.
  usePhone.setState({ states: { [MAC]: state({}, "host") } });
  native.earlierOutput.mockResolvedValue('{"cols":120,"bytes":"b2sNCg=="}');
  await render(<TerminalView hostId={MAC} sessionId="s1" />);
  await fireEvent.press(screen.getByRole("button", { name: "Earlier output" }));
  await pageReady();
  await act(() =>
    pageProps.onMessage({ nativeEvent: { data: '{"type":"drawn"}' } })
  );
  const { made } = pages;
  injected.length = 0;
  await act(() => pageProps.onRenderProcessGone());
  expect(pages.made).toBe(made + 1);
  expect(
    screen.getByRole("progressbar", { name: "Getting the earlier output" })
  ).toBeOnTheScreen();
  await pageReady();
  expect(
    injected.some((code) =>
      code.includes('window.kriyon.history(120,"b2sNCg==")')
    )
  ).toBe(true);
});
