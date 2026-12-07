import { beforeEach, expect, jest, test } from "@jest/globals";
import { act, fireEvent, render, screen } from "@testing-library/react-native";
import { Linking } from "react-native";
import fixture from "../../../../src/remote/fixtures/summaries.json" with {
  type: "json",
};
import type { HostSummary } from "../../../../src/remote/hostSummary.ts";
import {
  KriyonNative,
  type PairedHost,
  type ScreenFrameEvent,
} from "../../modules/kriyon-native/index.ts";
import { usePhone } from "../state/phone.ts";
import { ComputersScreen } from "./ComputersScreen.tsx";
import { HomeScreen } from "./HomeScreen.tsx";
import { PairScreen } from "./PairScreen.tsx";
import { SettingsScreen } from "./SettingsScreen.tsx";

jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: {
    addListener: jest.fn(() => ({ remove: jest.fn() })),
    cancelPairing: jest.fn(() => Promise.resolve()),
    finishPairing: jest.fn(),
    forget: jest.fn(() => Promise.resolve()),
    hosts: jest.fn(() => Promise.resolve([])),
    pair: jest.fn(),
    input: jest.fn(() => Promise.resolve()),
    pairByAccount: jest.fn(),
    setAlerts: jest.fn(),
    setLook: jest.fn(() => Promise.resolve()),
    setView: jest.fn(() => Promise.resolve()),
    start: jest.fn(),
    wake: jest.fn(),
  },
}));

jest.mock("./RelaySection.tsx", () => ({
  RelayOffer: () => null,
  RelaySection: () => null,
}));

const native = jest.mocked(KriyonNative);
const MORE = /\+1 more/;
const ASKING = /^Asking/;
const MAC = "ab".repeat(32);
const SCANNED = /scan/i;
const MAC_HEADER = /^Mac/;
const NO_COMPUTERS = /^No computers yet/;

const paired: PairedHost = {
  addrs: [],
  hostId: MAC,
  name: "Mac",
  pairedAtMs: 1,
  relayUrl: null,
};

const connected: HostSummary = {
  hostId: MAC,
  hostName: "Mac",
  link: "connected",
  mayStart: false,
  projects: [],
  refused: null,
  role: "controller",
  sessions: [
    {
      dialogOpen: true,
      id: "s1",
      lastChangeMs: 2,
      needsYou: true,
      projectId: "p",
      standing: "awaiting_input",
      status: "waiting",
      title: "Fix the build",
      mayType: false,
      typing: null,
    },
    {
      dialogOpen: false,
      id: "s2",
      lastChangeMs: 1,
      needsYou: false,
      projectId: "p",
      standing: "running",
      status: "running",
      title: "Write the docs",
      mayType: false,
      typing: null,
    },
  ],
};

beforeEach(() => {
  jest.clearAllMocks();
  usePhone.setState(usePhone.getInitialState());
});

const session = (
  over: Partial<HostSummary["sessions"][number]>
): HostSummary["sessions"][number] => ({
  dialogOpen: false,
  id: "s",
  lastChangeMs: 0,
  mayType: false,
  needsYou: false,
  projectId: "api",
  standing: "idle",
  status: "idle",
  title: "A session",
  typing: null,
  ...over,
});

test("before the phone has read its computers, nothing says there are none", async () => {
  // Not started yet: `hosts` is empty because nobody has read it.
  await render(<HomeScreen />);
  expect(screen.queryByText("No computers yet.")).toBeNull();
  await render(<ComputersScreen />);
  expect(screen.queryByText(NO_COMPUTERS)).toBeNull();
});

test("with no computer yet, home offers pairing", async () => {
  usePhone.setState({ deviceId: "a09aa5f47a67beef" });
  await render(<HomeScreen />);
  expect(screen.getByText("No computers yet.")).toBeOnTheScreen();
  await fireEvent.press(
    screen.getAllByRole("button", { name: "Pair a computer" })[0]
  );
  expect(usePhone.getState().screen).toEqual({ kind: "pair" });
});

test("home leads with what needs you, then what runs, in words", async () => {
  usePhone.setState({ hosts: [paired], states: { [MAC]: connected } });
  await render(<HomeScreen />);
  expect(
    screen.getByRole("header", { name: "Needs you, 1" })
  ).toBeOnTheScreen();
  // Under Needs you only: it isn't listed again below.
  expect(screen.getAllByText("Fix the build")).toHaveLength(1);
  expect(screen.getByText(ASKING)).toBeOnTheScreen();
  expect(screen.getByRole("header", { name: "Running, 1" })).toBeOnTheScreen();
  expect(screen.getByText("Write the docs")).toBeOnTheScreen();
  await fireEvent.press(screen.getByText("Fix the build"));
  expect(usePhone.getState().screen).toEqual({
    hostId: MAC,
    kind: "session",
    sessionId: "s1",
    view: "readable",
  });
});

test("a Controller answers Claude's question on home itself", async () => {
  const question = { options: ["Yes", "No"], text: "Run npm install zod?" };
  usePhone.setState({
    hosts: [paired],
    states: {
      [MAC]: {
        ...connected,
        sessions: [{ ...connected.sessions[0], question }],
      },
    },
  });
  await render(<HomeScreen />);
  expect(screen.getByText("Run npm install zod?")).toBeOnTheScreen();
  expect(screen.getByRole("button", { name: "1. Yes" })).toBeOnTheScreen();
  expect(screen.getByRole("button", { name: "2. No" })).toBeOnTheScreen();
  expect(screen.queryByRole("button", { name: "Answer" })).toBeNull();
  await fireEvent.press(screen.getByRole("button", { name: "1. Yes" }));
  // The screen comes on for the answer first, as on the readable view.
  expect(native.addListener).toHaveBeenCalledWith(
    "onScreenFrame",
    expect.any(Function)
  );
});

test("how an answer went on home doesn't stay under the next question", async () => {
  // Claude asks again at once, in the same words: the card stays, and
  // "Answered." under it would say the new question was dealt with.
  const question = { options: ["Yes", "No"], text: "Allow Bash?" };
  const asked = (questionAskedAt: string) => ({
    hosts: [paired],
    states: {
      [MAC]: {
        ...connected,
        sessions: [
          {
            ...connected.sessions[0],
            mayType: true,
            question,
            questionAskedAt,
          },
        ],
      } as HostSummary,
    },
  });
  usePhone.setState(asked("2026-07-02T10:00:00Z"));
  await render(<HomeScreen />);
  await fireEvent.press(screen.getByRole("button", { name: "1. Yes" }));
  const heard = native.addListener.mock.calls.find(
    ([name]) => name === "onScreenFrame"
  )?.[1] as unknown as (event: ScreenFrameEvent) => void;
  const frame = (bytes: number[]) =>
    act(() =>
      heard({ frame: new Uint8Array(bytes), hostId: MAC, sessionId: "s1" })
    );
  // The screen comes, the key goes, and the computer says it arrived.
  await frame([1, 0, 80, 0, 24, 0]);
  await frame([2, 1]);
  expect(await screen.findByText("Answered.")).toBeOnTheScreen();
  await act(() => usePhone.setState(asked("2026-07-02T10:00:09Z")));
  expect(screen.getByText("Allow Bash?")).toBeOnTheScreen();
  expect(screen.queryByText("Answered.")).toBeNull();
});

test("an answer held back on home says so under the question that took its place", async () => {
  const question = { options: ["Yes", "No"], text: "Allow Bash?" };
  const asked = (questionAskedAt: string) => ({
    hosts: [paired],
    states: {
      [MAC]: {
        ...connected,
        sessions: [
          {
            ...connected.sessions[0],
            mayType: true,
            question,
            questionAskedAt,
          },
        ],
      } as HostSummary,
    },
  });
  usePhone.setState(asked("2026-07-02T10:00:00Z"));
  await render(<HomeScreen />);
  await fireEvent.press(screen.getByRole("button", { name: "1. Yes" }));
  const heard = native.addListener.mock.calls.find(
    ([name]) => name === "onScreenFrame"
  )?.[1] as unknown as (event: ScreenFrameEvent) => void;
  // Answered at the computer; the next prompt asks the same.
  await act(() => usePhone.setState(asked("2026-07-02T10:00:09Z")));
  await act(() =>
    heard({
      frame: new Uint8Array([1, 0, 80, 0, 24, 0]),
      hostId: MAC,
      sessionId: "s1",
    })
  );
  expect(native.input).not.toHaveBeenCalled();
  expect(
    await screen.findByText("The question changed, so your answer wasn't sent.")
  ).toBeOnTheScreen();
});

test("a Viewer's question opens where it is answered, with its first two options shown", async () => {
  const question = {
    options: ["Attach the listener", "Mock the network", "Retry"],
    text: "Which fix do you want?",
  };
  usePhone.setState({
    hosts: [paired],
    states: {
      [MAC]: {
        ...connected,
        role: "viewer",
        sessions: [{ ...connected.sessions[0], question }],
      },
    },
  });
  await render(<HomeScreen />);
  expect(screen.getByText("Which fix do you want?")).toBeOnTheScreen();
  expect(screen.getByText(MORE)).toBeOnTheScreen();
  expect(screen.queryByText("Retry")).toBeNull();
  // Its choices are buttons on the session's readable view (ADR-0063).
  await fireEvent.press(screen.getByRole("button", { name: "Answer" }));
  expect(usePhone.getState().screen).toMatchObject({ view: "readable" });
});

test("a turn waiting for you shows its summary and diff once the computer sends them", async () => {
  const turn = session({
    id: "t",
    needsYou: true,
    standing: "awaiting_input",
    status: "waiting",
    title: "Add rate limits",
  });
  usePhone.setState({
    hosts: [paired],
    states: { [MAC]: { ...connected, sessions: [turn] } },
  });
  const view = await render(<HomeScreen />);
  expect(screen.getByText("Your turn")).toBeOnTheScreen();
  expect(screen.queryByText("4 files")).toBeNull();
  await view.unmount();
  usePhone.setState({
    states: {
      [MAC]: {
        ...connected,
        sessions: [
          {
            ...turn,
            diff: { added: 128, files: 4, removed: 31 },
            turnSummary: "Added a token bucket per IP.",
          },
        ],
      },
    },
  });
  await render(<HomeScreen />);
  expect(screen.getByText("Added a token bucket per IP.")).toBeOnTheScreen();
  expect(screen.getByText("4 files")).toBeOnTheScreen();
  expect(screen.getByText("+128")).toBeOnTheScreen();
  await fireEvent.press(screen.getByRole("button", { name: "Reply" }));
  expect(usePhone.getState().screen).toMatchObject({ sessionId: "t" });
});

test("home says what a running session runs, and shows the newest five idle ones", async () => {
  const idle = Array.from({ length: 7 }, (_, i) =>
    session({ id: `i${i}`, lastChangeMs: 100 - i, title: `Idle ${i}` })
  );
  usePhone.setState({
    hosts: [paired],
    states: {
      [MAC]: {
        ...connected,
        sessions: [
          session({
            activity: "Bash · pnpm test",
            id: "r",
            standing: "running",
            status: "running",
            title: "Migrate auth",
          }),
          ...idle,
        ],
      },
    },
  });
  await render(<HomeScreen />);
  expect(screen.getByText("Bash · pnpm test")).toBeOnTheScreen();
  expect(screen.getByRole("header", { name: "Idle, 7" })).toBeOnTheScreen();
  expect(screen.getByText("Idle 4")).toBeOnTheScreen();
  expect(screen.queryByText("Idle 5")).toBeNull();
  await fireEvent.press(
    screen.getByRole("button", { name: "Show all idle sessions" })
  );
  expect(screen.getByText("Idle 6")).toBeOnTheScreen();
});

test("the tab bar goes to Computers and Settings", async () => {
  usePhone.setState({ hosts: [paired], states: { [MAC]: connected } });
  await render(<HomeScreen />);
  await fireEvent.press(screen.getByRole("tab", { name: "Computers" }));
  expect(usePhone.getState().screen).toEqual({ kind: "computers" });
  await fireEvent.press(screen.getByRole("tab", { name: "Settings" }));
  expect(usePhone.getState().screen).toEqual({ kind: "settings" });
});

test("a computer that is away takes one line that opens Computers, and its sessions don't need you here", async () => {
  usePhone.setState({
    hosts: [paired],
    states: { [MAC]: { ...connected, link: "lost" } },
  });
  await render(<HomeScreen />);
  expect(screen.getByText("Reconnecting · Controller")).toBeOnTheScreen();
  expect(screen.queryByText("Needs you")).toBeNull();
  await fireEvent.press(screen.getByText("Reconnecting · Controller"));
  expect(usePhone.getState().screen).toEqual({ kind: "computers" });
});

test("pairing takes the pasted code and shows the digits to type there", async () => {
  native.pair.mockResolvedValue("123456");
  native.finishPairing.mockReturnValue(new Promise(() => undefined));
  usePhone.setState({ screen: { kind: "pair" } });
  await render(<PairScreen />);
  expect(screen.getByLabelText("Step 1 of 2: Scan the code")).toBeOnTheScreen();
  await fireEvent.changeText(
    screen.getByLabelText("Pairing code from the computer"),
    "kriyon-pair:1:abc"
  );
  await fireEvent.press(screen.getByRole("button", { name: "Connect" }));
  expect(
    await screen.findByLabelText("Pairing code 1 2 3 4 5 6")
  ).toBeOnTheScreen();
  expect(
    screen.getByLabelText("Step 2 of 2: Confirm on the computer")
  ).toBeOnTheScreen();
  expect(screen.getByText("Waiting for the computer…")).toBeOnTheScreen();
  // Not sent yet: nothing said about the role or when the code runs out.
  expect(screen.queryByText("This phone will be")).toBeNull();
  expect(native.pair).toHaveBeenCalledWith("kriyon-pair:1:abc");
  await fireEvent.press(screen.getByRole("button", { name: "Cancel" }));
  expect(native.cancelPairing).toHaveBeenCalled();
  expect(usePhone.getState().screen).toEqual({ kind: "home" });
});

test("the code step says the role and the time left once the computer sends them", async () => {
  usePhone.setState({
    pairing: {
      code: "482913",
      expiresAtMs: Date.now() + 252_000,
      phase: "code",
      role: "controller",
    },
  });
  await render(<PairScreen />);
  expect(screen.getByText("Controller")).toBeOnTheScreen();
  expect(screen.getByText("Code expires in")).toBeOnTheScreen();
});

const THIS_COMPUTER = /this computer/;

test("the code step says plainly what this phone may do on that computer", async () => {
  const at = (role: "controller" | "viewer") =>
    usePhone.setState({
      pairing: { code: "482913", expiresAtMs: null, phase: "code", role },
    });
  at("viewer");
  await render(<PairScreen />);
  expect(screen.getByText("This phone will be")).toBeOnTheScreen();
  expect(screen.queryByText(THIS_COMPUTER)).toBeNull();
  expect(
    screen.getByText(
      "It can watch sessions there, not type. The computer chose this, not the phone."
    )
  ).toBeOnTheScreen();
  at("controller");
  expect(
    await screen.findByText(
      "It can type into sessions there: anything you can do in a terminal. The computer chose this, not the phone."
    )
  ).toBeOnTheScreen();
});

test("a failed pairing says why", async () => {
  usePhone.setState({
    pairing: { phase: "failed", reason: "that isn't a Kriyon pairing code" },
  });
  await render(<PairScreen />);
  expect(
    screen.getByText("that isn't a Kriyon pairing code")
  ).toBeOnTheScreen();
});

test("alerts are a switch that says whether they are on, and turns them off", async () => {
  usePhone.setState({ alertsOn: true, push: "on" });
  native.setAlerts.mockResolvedValue();
  await render(<SettingsScreen />);
  const alerts = screen.getByRole("switch", { name: "Alerts" });
  expect(alerts).toBeChecked();
  await fireEvent(alerts, "valueChange", false);
  expect(native.setAlerts).toHaveBeenCalledWith(false);
  expect(screen.getByRole("switch", { name: "Alerts" })).not.toBeChecked();
});

test("settings say where alerts stand, in a word and in full", async () => {
  usePhone.setState({ push: "unavailable: no aps-environment" });
  await render(<SettingsScreen />);
  expect(screen.getByText("Unavailable")).toBeOnTheScreen();
  expect(
    screen.getByText("Alerts can't reach this phone right now.")
  ).toBeOnTheScreen();
});

test("a build without alerts says so plainly, with no switch that can't work", async () => {
  usePhone.setState({ push: "needs Firebase" });
  await render(<SettingsScreen />);
  expect(
    screen.getByText(
      "This build of Kriyon can't get alerts. The App Store and Google Play builds can."
    )
  ).toBeOnTheScreen();
  expect(screen.getByText("Not in this build")).toBeOnTheScreen();
  expect(screen.queryByRole("switch", { name: "Alerts" })).toBeNull();
});

test("alerts the phone doesn't allow lead to the phone's settings", async () => {
  usePhone.setState({ push: "not allowed" });
  await render(<SettingsScreen />);
  const open = jest.spyOn(Linking, "openSettings").mockResolvedValue(undefined);
  await fireEvent.press(
    screen.getByRole("button", { name: "Open phone settings" })
  );
  expect(open).toHaveBeenCalled();
});

test("the phone's theme is picked in settings, Match phone at first", async () => {
  await render(<SettingsScreen />);
  expect(screen.getByRole("radio", { name: "Match phone" })).toBeChecked();
  await fireEvent.press(screen.getByRole("radio", { name: "Dracula" }));
  expect(native.setLook).toHaveBeenCalledWith("dracula");
  expect(screen.getByRole("radio", { name: "Dracula" })).toBeChecked();
  expect(screen.getByRole("radio", { name: "Match phone" })).not.toBeChecked();
});

test("a project on Computers starts a new session in it", async () => {
  usePhone.setState({
    hosts: [paired],
    states: {
      [MAC]: {
        ...connected,
        mayStart: true,
        projects: [{ id: "p", name: "api", parked: false }],
      },
    },
  });
  await render(<ComputersScreen />);
  await fireEvent.press(
    screen.getByRole("button", { name: "api, 2 open sessions" })
  );
  expect(usePhone.getState().screen).toEqual({ hostId: MAC, kind: "new" });
  expect(usePhone.getState().newSessionProject).toBe("p");
});

test("settings show this phone's key", async () => {
  usePhone.setState({ deviceId: "a09aa5f47a67beef" });
  await render(<SettingsScreen />);
  expect(screen.getByText("a09a·a5f4·7a67")).toBeOnTheScreen();
});

test("a computer is forgotten from its details on Computers", async () => {
  usePhone.setState({ hosts: [paired], states: { [MAC]: connected } });
  await render(<ComputersScreen />);
  expect(screen.queryByRole("button", { name: "Forget Mac" })).toBeNull();
  await fireEvent.press(screen.getByRole("button", { name: MAC_HEADER }));
  await fireEvent.press(screen.getByRole("button", { name: "Forget Mac" }));
  expect(native.forget).toHaveBeenCalledWith(MAC);
  expect(usePhone.getState().hosts).toEqual([]);
});

test("a Forget that fails says why, and the computer stays", async () => {
  native.forget.mockRejectedValueOnce(
    new Error("Kriyon couldn't read or save its data on this phone.")
  );
  usePhone.setState({ hosts: [paired], states: { [MAC]: connected } });
  await render(<ComputersScreen />);
  await fireEvent.press(screen.getByRole("button", { name: MAC_HEADER }));
  await fireEvent.press(screen.getByRole("button", { name: "Forget Mac" }));
  expect(
    screen.getByText("Kriyon couldn't read or save its data on this phone.")
  ).toBeOnTheScreen();
  expect(usePhone.getState().hosts).toEqual([paired]);
});

test("a theme that couldn't be kept goes back, and says why", async () => {
  native.setLook.mockRejectedValueOnce(
    new Error("Kriyon couldn't read or save its data on this phone.")
  );
  await render(<SettingsScreen />);
  await fireEvent.press(screen.getByRole("radio", { name: "Dracula" }));
  expect(screen.getByRole("radio", { name: "Match phone" })).toBeChecked();
  expect(
    screen.getByText("Kriyon couldn't read or save its data on this phone.")
  ).toBeOnTheScreen();
});

// The computer's own words, from the fixture Rust writes and checks.
test("home and Computers show every part a computer sends, from Rust's own fixture", async () => {
  const sent = fixture.hostSummary as HostSummary;
  usePhone.setState({ hosts: [paired], states: { [MAC]: sent } });
  const home = await render(<HomeScreen />);
  // The question and its options, the running tool.
  expect(screen.getByText("Which db?")).toBeOnTheScreen();
  expect(screen.getByText("Postgres", { exact: false })).toBeOnTheScreen();
  expect(screen.getByText("SQLite", { exact: false })).toBeOnTheScreen();
  expect(screen.getByText("Bash · pnpm test")).toBeOnTheScreen();
  await home.unmount();
  // How the link runs, the plan's use.
  await render(<ComputersScreen />);
  expect(screen.getByText("Connected · direct · Controller")).toBeOnTheScreen();
  expect(screen.getByText("Claude usage · 5-hour limit")).toBeOnTheScreen();
  expect(screen.getByLabelText("40 percent used")).toBeOnTheScreen();
});

test("a finished turn from Rust's fixture shows its summary and diff", async () => {
  const sent = fixture.hostSummary as HostSummary;
  const [asking, ...rest] = sent.sessions;
  // The same session, its dialog closed: a turn waiting for a reply.
  const turn = {
    ...asking,
    dialogOpen: false,
    question: null,
  } as HostSummary["sessions"][number];
  usePhone.setState({
    hosts: [paired],
    states: { [MAC]: { ...sent, sessions: [turn, ...rest] } },
  });
  await render(<HomeScreen />);
  expect(screen.getByText("Fixed it.")).toBeOnTheScreen();
  expect(
    screen.getByLabelText("2 files changed, 10 lines added, 3 removed")
  ).toBeOnTheScreen();
});

test("a pairing asked through the relay account says nothing of a QR code", async () => {
  native.pairByAccount.mockResolvedValue(
    JSON.stringify({ code: "295463", expiresAtMs: null, role: "controller" })
  );
  native.finishPairing.mockReturnValue(new Promise(() => undefined));
  usePhone
    .getState()
    .pairByAccount(MAC)
    .catch(() => undefined);
  await render(<PairScreen />);
  expect(
    await screen.findByLabelText("Pairing code 2 9 5 4 6 3")
  ).toBeOnTheScreen();
  expect(
    screen.getByText(
      "The computer asks for it now, in front of whatever is open. It proves this phone is the one asking."
    )
  ).toBeOnTheScreen();
  expect(screen.queryByText(SCANNED)).toBeNull();
  expect(
    screen.getByLabelText("Step 2 of 2: Confirm on the computer")
  ).toBeOnTheScreen();
  expect(screen.getByText("1 · Ask the computer")).toBeOnTheScreen();
});

test("a pairing asked through the relay account still says so once paired", async () => {
  usePhone.setState({
    pairing: {
      byAccount: true,
      hostId: MAC,
      name: "Studio Mac",
      phase: "paired",
    },
  });
  await render(<PairScreen />);
  expect(screen.getByText("Paired with Studio Mac.")).toBeOnTheScreen();
  expect(screen.getByText("1 · Ask the computer")).toBeOnTheScreen();
  expect(screen.queryByText("1 · Scan the code")).toBeNull();
});

test("pulling Home down dials every computer again at once", async () => {
  usePhone.setState({ hosts: [paired], states: { [MAC]: connected } });
  const view = await render(<HomeScreen />);
  // The pull, as the scroll view's refresh control hears it.
  const scroll = view.getByTestId("home-scroll");
  const control = (
    scroll.props.refreshControl as { props: { onRefresh: () => void } }
  ).props;
  await act(() => control.onRefresh());
  expect(native.wake).toHaveBeenCalledTimes(1);
});
