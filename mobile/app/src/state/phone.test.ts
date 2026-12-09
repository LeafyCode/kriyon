import { beforeEach, expect, jest, test } from "@jest/globals";
import type { HostSummary } from "../../../../src/remote/hostSummary.ts";
import type { PairedHost } from "../../modules/kriyon-native/index.ts";
import { KriyonNative } from "../../modules/kriyon-native/index.ts";
import { readableKey, toBase64, usePhone } from "./phone.ts";
import { registerPush } from "./push.ts";

jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: {
    addListener: jest.fn(() => ({ remove: jest.fn() })),
    alertsOn: jest.fn(() => true),
    look: jest.fn(() => ""),
    cancelPairing: jest.fn(),
    compose: jest.fn(),
    earlierOutput: jest.fn(),
    finishPairing: jest.fn(),
    forget: jest.fn(),
    giveBack: jest.fn(),
    hosts: jest.fn(),
    input: jest.fn(),
    loadOlder: jest.fn(),
    pair: jest.fn(),
    pairByAccount: jest.fn(),
    setAlerts: jest.fn(),
    setLook: jest.fn(() => Promise.resolve()),
    setView: jest.fn(),
    start: jest.fn(),
    wake: jest.fn(),
  },
}));

jest.mock("./push.ts", () => ({
  registerPush: jest.fn(() => Promise.resolve("on")),
}));

const native = jest.mocked(KriyonNative);

const MAC = "ab".repeat(32);
const STUDIO = "cd".repeat(32);

const paired = (hostId: string, name: string): PairedHost => ({
  addrs: [],
  hostId,
  name,
  pairedAtMs: 1,
  relayUrl: null,
});

const host = (over: Partial<HostSummary>): HostSummary => ({
  hostId: MAC,
  hostName: "Mac",
  link: "connected",
  mayStart: false,
  projects: [],
  refused: null,
  role: "controller",
  sessions: [],
  ...over,
});

beforeEach(() => {
  jest.clearAllMocks();
  usePhone.setState(usePhone.getInitialState());
});

test("starting reads this phone's id and its computers", async () => {
  native.start.mockResolvedValue("ef".repeat(32));
  native.hosts.mockResolvedValue([paired(MAC, "Mac")]);
  await usePhone.getState().start("Test phone");
  const state = usePhone.getState();
  expect(state.deviceId).toBe("ef".repeat(32));
  expect(state.hosts.map((one) => one.name)).toEqual(["Mac"]);
  expect(native.start).toHaveBeenCalledWith("Test phone");
  expect(state.push).toBe("on");
});

test("a computer Rust has said nothing of yet counts as dialed from the start", async () => {
  // Seen on a real phone: after the app reloaded, Rust (still dialing, so
  // nothing changed) said nothing, and the card said "Connecting…" forever.
  const clock = jest.spyOn(Date, "now").mockReturnValue(1000);
  usePhone.setState({
    states: { [STUDIO]: host({ hostId: STUDIO, link: "connected" }) },
  });
  native.start.mockResolvedValue("ef".repeat(32));
  native.hosts.mockResolvedValue([
    paired(MAC, "Mac"),
    paired(STUDIO, "Studio"),
  ]);
  await usePhone.getState().start("Test phone");
  expect(usePhone.getState().dialingSince).toEqual({ [MAC]: 1000 });
  clock.mockRestore();
});

test("the phone's theme starts as the person left it, and a new one is kept", async () => {
  native.start.mockResolvedValue("ef".repeat(32));
  native.hosts.mockResolvedValue([]);
  native.look.mockReturnValue("dracula");
  await usePhone.getState().start("Test phone");
  expect(usePhone.getState().look).toBe("dracula");
  await usePhone.getState().setLook(null);
  expect(usePhone.getState().look).toBeNull();
  expect(native.setLook).toHaveBeenCalledWith("");
  await usePhone.getState().setLook("nord");
  expect(native.setLook).toHaveBeenLastCalledWith("nord");
});

test("a theme the phone couldn't keep goes back to the one before", async () => {
  native.start.mockResolvedValue("ef".repeat(32));
  native.hosts.mockResolvedValue([]);
  native.look.mockReturnValue("dracula");
  await usePhone.getState().start("Test phone");
  native.setLook.mockRejectedValueOnce(new Error("store"));
  await expect(usePhone.getState().setLook("nord")).rejects.toThrow("store");
  // Shown as picked only while it was being kept.
  expect(usePhone.getState().look).toBe("dracula");
});

test("alerts follow a push token renewed later: one that didn't reach Rust is said", async () => {
  native.start.mockResolvedValue(MAC);
  native.hosts.mockResolvedValue([]);
  await usePhone.getState().start("Test phone");
  expect(usePhone.getState().push).toBe("on");
  const [renewed] = jest.mocked(registerPush).mock.calls[0] ?? [];
  renewed?.("unavailable: store is locked");
  expect(usePhone.getState().push).toBe("unavailable: store is locked");
});

test("a start that fails says why", async () => {
  native.start.mockRejectedValue(new Error("keychain read failed (-25308)"));
  await usePhone.getState().start("Test phone");
  expect(usePhone.getState().startError).toBe("keychain read failed (-25308)");
});

test("pairing shows the code with the role and time the computer offers", async () => {
  native.pair.mockResolvedValue(
    '{"code":"123456","role":"controller","expiresAtMs":1800000000000}'
  );
  native.finishPairing.mockReturnValue(new Promise(() => undefined));
  usePhone.getState().pair("kriyon-pair:1:ab");
  await Promise.resolve();
  await Promise.resolve();
  expect(usePhone.getState().pairing).toEqual({
    code: "123456",
    expiresAtMs: 1_800_000_000_000,
    phase: "code",
    role: "controller",
  });
});

test("a code step without its role or time still shows the code", async () => {
  native.pair.mockResolvedValue('{"code":"654321","role":"admin"}');
  native.finishPairing.mockReturnValue(new Promise(() => undefined));
  usePhone.getState().pair("kriyon-pair:1:ab");
  await Promise.resolve();
  await Promise.resolve();
  expect(usePhone.getState().pairing).toEqual({
    code: "654321",
    expiresAtMs: null,
    phase: "code",
    role: null,
  });
});

test("pairing shows the code, then the computer it paired with", async () => {
  native.pair.mockResolvedValue('{"code":"123456"}');
  native.finishPairing.mockResolvedValue(paired(MAC, "Mac"));
  native.hosts.mockResolvedValue([paired(MAC, "Mac")]);
  const done = usePhone.getState().pair("kriyon-pair:1:ab");
  await Promise.resolve();
  await Promise.resolve();
  expect(usePhone.getState().pairing).toMatchObject({
    code: "123456",
    phase: "code",
  });
  await done;
  expect(usePhone.getState().pairing).toEqual({
    hostId: MAC,
    name: "Mac",
    phase: "paired",
  });
  expect(usePhone.getState().hosts).toHaveLength(1);
});

test("a pairing asked through the relay account is still one once paired", async () => {
  native.pairByAccount.mockResolvedValue('{"code":"123456"}');
  native.finishPairing.mockResolvedValue(paired(MAC, "Mac"));
  native.hosts.mockResolvedValue([paired(MAC, "Mac")]);
  await usePhone.getState().pairByAccount(MAC);
  expect(usePhone.getState().pairing).toEqual({
    byAccount: true,
    hostId: MAC,
    name: "Mac",
    phase: "paired",
  });
});

test("an empty paste is refused before Rust", async () => {
  await usePhone.getState().pair("   ");
  expect(native.pair).not.toHaveBeenCalled();
  expect(usePhone.getState().pairing.phase).toBe("failed");
});

test("a pairing Rust refuses says why", async () => {
  native.pair.mockRejectedValue(new Error("that isn't a Kriyon pairing code"));
  await usePhone.getState().pair("kriyon-pair:1:zz");
  expect(usePhone.getState().pairing).toEqual({
    phase: "failed",
    reason: "that isn't a Kriyon pairing code",
  });
});

test("backing out of a pairing cancels it in Rust", async () => {
  native.cancelPairing.mockResolvedValue();
  usePhone.setState({ pairing: { code: "123456", phase: "code" } });
  await usePhone.getState().cancelPairing();
  expect(native.cancelPairing).toHaveBeenCalled();
  expect(usePhone.getState().pairing.phase).toBe("idle");
});

/** A promise settled from outside, as a native call still on its way. */
function pending<T>() {
  let resolve: (value: T) => void = () => undefined;
  let reject: (error: Error) => void = () => undefined;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, reject, resolve };
}

/** Let what waits on settled promises run. */
function settle() {
  return new Promise<void>((done) => {
    setTimeout(done, 0);
  });
}

test("Cancel while still connecting cancels: the code never shows, and Rust's pairing is stopped once it has one", async () => {
  // Seen: Cancel during "Connecting…" went home, then the code showed
  // anyway, since Rust had no pairing to cancel until it had connected.
  native.cancelPairing.mockResolvedValue();
  const offer = pending<string>();
  native.pair.mockReturnValue(offer.promise);
  const pairing = usePhone.getState().pair("kriyon-pair:1:ab");
  expect(usePhone.getState().pairing.phase).toBe("working");
  await usePhone.getState().cancelPairing();
  expect(native.cancelPairing).toHaveBeenCalledTimes(1);
  offer.resolve('{"code":"123456"}');
  await pairing;
  expect(usePhone.getState().pairing).toEqual({ phase: "idle" });
  expect(native.cancelPairing).toHaveBeenCalledTimes(2);
  expect(native.finishPairing).not.toHaveBeenCalled();
});

test("a cancelled pairing that fails later says nothing over the one that followed", async () => {
  native.cancelPairing.mockResolvedValue();
  const first = pending<string>();
  native.pair.mockReturnValueOnce(first.promise);
  const cancelled = usePhone.getState().pair("kriyon-pair:1:ab");
  await usePhone.getState().cancelPairing();
  native.pair.mockResolvedValueOnce('{"code":"654321"}');
  native.finishPairing.mockReturnValue(new Promise(() => undefined));
  usePhone.getState().pair("kriyon-pair:1:cd");
  await settle();
  expect(usePhone.getState().pairing).toMatchObject({ code: "654321" });
  first.reject(new Error("that computer didn't answer"));
  await cancelled;
  expect(usePhone.getState().pairing).toMatchObject({
    code: "654321",
    phase: "code",
  });
});

test("a cancelled pairing that connects while the next still connects is left for the next to replace", async () => {
  // Rust keeps one pairing: cancelling now could stop the next one's,
  // which replaces this one when it comes.
  native.cancelPairing.mockResolvedValue();
  const first = pending<string>();
  const second = pending<string>();
  native.pair
    .mockReturnValueOnce(first.promise)
    .mockReturnValueOnce(second.promise);
  native.finishPairing.mockReturnValue(new Promise(() => undefined));
  const cancelled = usePhone.getState().pair("kriyon-pair:1:ab");
  await usePhone.getState().cancelPairing();
  usePhone.getState().pair("kriyon-pair:1:cd");
  first.resolve('{"code":"111111"}');
  await cancelled;
  expect(native.cancelPairing).toHaveBeenCalledTimes(1);
  expect(usePhone.getState().pairing.phase).toBe("working");
  second.resolve('{"code":"222222"}');
  await settle();
  expect(usePhone.getState().pairing).toMatchObject({ code: "222222" });
});

test("a second pairing asked while one connects or shows its code is not started", async () => {
  native.pair.mockReturnValue(new Promise(() => undefined));
  usePhone.getState().pair("kriyon-pair:1:ab");
  usePhone.getState().pair("kriyon-pair:1:ab");
  expect(native.pair).toHaveBeenCalledTimes(1);
  usePhone.setState({ pairing: { code: "123456", phase: "code" } });
  await usePhone.getState().pair("kriyon-pair:1:cd");
  await usePhone.getState().pair("not a code");
  await usePhone.getState().pairByAccount(STUDIO);
  expect(native.pair).toHaveBeenCalledTimes(1);
  expect(native.pairByAccount).not.toHaveBeenCalled();
  // The code showing stays; pairing by account still shows its screen.
  expect(usePhone.getState().pairing).toMatchObject({ code: "123456" });
  expect(usePhone.getState().screen).toEqual({ kind: "pair" });
});

test("the phone's Back goes home from any screen, and leaves the app from home", () => {
  native.cancelPairing.mockResolvedValue();
  expect(usePhone.getState().back()).toBe(false);
  usePhone.setState({
    screen: { hostId: MAC, kind: "session", sessionId: "s1" },
  });
  expect(usePhone.getState().back()).toBe(true);
  expect(usePhone.getState().screen).toEqual({ kind: "home" });
  usePhone.setState({ screen: { hostId: MAC, kind: "new" } });
  expect(usePhone.getState().back()).toBe(true);
  expect(usePhone.getState().screen).toEqual({ kind: "home" });
});

test("Back from pairing cancels it in Rust, as its Cancel does", async () => {
  native.cancelPairing.mockResolvedValue();
  usePhone.setState({
    pairing: { code: "123456", phase: "code" },
    screen: { kind: "pair" },
  });
  expect(usePhone.getState().back()).toBe(true);
  await Promise.resolve();
  expect(native.cancelPairing).toHaveBeenCalled();
  expect(usePhone.getState().screen).toEqual({ kind: "home" });
});

test("each computer's state is kept as Rust last said", () => {
  usePhone.getState().hostChanged(host({ link: "connecting" }));
  usePhone.getState().hostChanged(host({ link: "lost" }));
  expect(usePhone.getState().states[MAC]?.link).toBe("lost");
});

test("how long each computer has been dialed without an answer is kept", () => {
  const clock = jest.spyOn(Date, "now").mockReturnValue(1000);
  usePhone.getState().hostChanged(host({ link: "connecting" }));
  clock.mockReturnValue(5000);
  // Rust says it again while dialing: the wait started at the first.
  usePhone.getState().hostChanged(host({ link: "connecting" }));
  expect(usePhone.getState().dialingSince[MAC]).toBe(1000);
  usePhone.getState().hostChanged(host({ link: "connected" }));
  expect(usePhone.getState().dialingSince[MAC]).toBeUndefined();
  clock.mockRestore();
});

test("forgetting a computer drops it and its state, and leaves its screen", async () => {
  native.forget.mockResolvedValue();
  usePhone.setState({
    hosts: [paired(MAC, "Mac"), paired(STUDIO, "Studio")],
    screen: { hostId: MAC, kind: "session", sessionId: "s" },
    states: { [MAC]: host({}) },
  });
  await usePhone.getState().forget(MAC);
  const state = usePhone.getState();
  expect(state.hosts.map((one) => one.hostId)).toEqual([STUDIO]);
  expect(state.states[MAC]).toBeUndefined();
  expect(state.screen).toEqual({ kind: "home" });
});

test("bytes travel to the terminal page as base64", () => {
  expect(toBase64(new Uint8Array([]))).toBe("");
  expect(toBase64(new Uint8Array([104, 105]))).toBe("aGk=");
  expect(toBase64(new Uint8Array([0, 255, 27, 91]))).toBe("AP8bWw==");
  const big = new Uint8Array(100_000).fill(65);
  expect(toBase64(big)).toHaveLength(133_336);
});

/** The views asked of Rust, as [seq, open, screen, entries]. */
function viewsAsked(): [number, boolean, string, boolean][] {
  return native.setView.mock.calls.map(
    ([, , seq, open, screen, entries]) =>
      [seq, open, screen, entries] as [number, boolean, string, boolean]
  );
}

test("each change to a session's view goes to Rust whole, numbered, without waiting", () => {
  // Rust is slow to answer: nothing waits on it.
  native.setView.mockReturnValue(new Promise<void>(() => undefined));
  const { closeReadable, hideScreen, openReadable, showScreen } =
    usePhone.getState();
  openReadable(MAC, "s");
  showScreen(MAC, "s", "terminal");
  hideScreen(MAC, "s", "terminal");
  closeReadable(MAC, "s");
  const asked = viewsAsked();
  expect(
    asked.map(([, open, screen, entries]) => [open, screen, entries])
  ).toEqual([
    [true, "off", true],
    [true, "fresh", true],
    [true, "off", true],
    [false, "off", false],
  ]);
  const seqs = asked.map(([seq]) => seq);
  expect(seqs).toEqual([...seqs].sort((a, b) => a - b));
  expect(new Set(seqs).size).toBe(seqs.length);
  expect(
    native.setView.mock.calls.every(
      ([host, session]) => host === MAC && session === "s"
    )
  ).toBe(true);
});

const ENTRIES = {
  entries: [
    { kind: "you" as const, seq: 1, text: "Fix the login bug" },
    { done: false, kind: "claude" as const, seq: 2, text: "Looking" },
  ],
  moreOlder: false,
  older: [],
  unavailable: null,
};

test("asking for older entries tells Rust, and shows it loading until they come", async () => {
  const key = readableKey(MAC, "s1");
  usePhone.setState({ reading: { [key]: true } });
  native.loadOlder.mockResolvedValue(true);
  await usePhone.getState().loadOlder(MAC, "s1");
  expect(native.loadOlder).toHaveBeenCalledWith(MAC, "s1");
  expect(usePhone.getState().loadingOlder[key]).toBe(true);
  usePhone
    .getState()
    .entriesChanged({ hostId: MAC, sessionId: "s1", summary: ENTRIES });
  expect(usePhone.getState().loadingOlder[key]).toBeUndefined();
});

test("a page that comes before the ask returns leaves nothing loading", async () => {
  const key = readableKey(MAC, "s1");
  usePhone.setState({ reading: { [key]: true } });
  native.loadOlder.mockImplementation(() => {
    usePhone
      .getState()
      .entriesChanged({ hostId: MAC, sessionId: "s1", summary: ENTRIES });
    return Promise.resolve(true);
  });
  await usePhone.getState().loadOlder(MAC, "s1");
  expect(usePhone.getState().loadingOlder[key]).toBeUndefined();
});

test("an ask Rust didn't send, or one that failed, shows nothing loading", async () => {
  const key = readableKey(MAC, "s1");
  native.loadOlder.mockResolvedValue(false);
  await usePhone.getState().loadOlder(MAC, "s1");
  expect(usePhone.getState().loadingOlder[key]).toBeUndefined();
  native.loadOlder.mockRejectedValue(new Error("The link went."));
  await usePhone.getState().loadOlder(MAC, "s1");
  expect(usePhone.getState().loadingOlder[key]).toBeUndefined();
});

test("views are numbered above any a run of the app before could have asked", async () => {
  native.setView.mockResolvedValue();
  const before = Date.now() * 1000;
  await usePhone.getState().openReadable(MAC, "s1");
  expect(viewsAsked()[0]?.[0]).toBeGreaterThanOrEqual(before);
});

test("a screen asked for again comes fresh; one already on stays as it is otherwise", async () => {
  native.setView.mockResolvedValue();
  const { openReadable, readEntries, showScreen } = usePhone.getState();
  await openReadable(MAC, "s1");
  await showScreen(MAC, "s1", "terminal");
  await showScreen(MAC, "s1", "terminal");
  readEntries(MAC, "s1", false);
  expect(viewsAsked().map(([, , screen]) => screen)).toEqual([
    "off",
    "fresh",
    "fresh",
    "kept",
  ]);
});

test("the terminal's screen is shown or hidden only on an open session", async () => {
  // Seen leaving a session from its terminal: the session closed, then the
  // terminal's own goodbye turned its screen off, which opened it again.
  native.setView.mockResolvedValue();
  const { closeReadable, hideScreen, openReadable, showScreen } =
    usePhone.getState();
  await showScreen(MAC, "s1", "terminal");
  await hideScreen(MAC, "s1", "terminal");
  expect(native.setView).not.toHaveBeenCalled();
  await openReadable(MAC, "s1");
  await showScreen(MAC, "s1", "terminal");
  await closeReadable(MAC, "s1");
  native.setView.mockClear();
  await hideScreen(MAC, "s1", "terminal");
  expect(native.setView).not.toHaveBeenCalled();
  expect(usePhone.getState().views).toEqual({});
});

test("a session's screen stays on until everyone who asked for it has let it go", async () => {
  native.setView.mockResolvedValue();
  const { hideScreen, openReadable, showScreen } = usePhone.getState();
  await openReadable(MAC, "s1");
  await showScreen(MAC, "s1", "answer");
  await showScreen(MAC, "s1", "terminal");
  native.setView.mockClear();
  // The answer is done; the terminal still shows.
  await hideScreen(MAC, "s1", "answer");
  // Hidden twice by one asker: still only its own ask.
  await hideScreen(MAC, "s1", "answer");
  expect(native.setView).not.toHaveBeenCalled();
  await hideScreen(MAC, "s1", "terminal");
  expect(
    viewsAsked().map(([, open, screen, entries]) => [open, screen, entries])
  ).toEqual([[true, "off", true]]);
});

test("an answer opens a session that isn't open for its screen, and closes it after", async () => {
  // From Home, where no session is open.
  native.setView.mockResolvedValue();
  const { hideScreen, showScreen } = usePhone.getState();
  await showScreen(MAC, "s1", "answer");
  await hideScreen(MAC, "s1", "answer");
  expect(
    viewsAsked().map(([, open, screen, entries]) => [open, screen, entries])
  ).toEqual([
    [true, "fresh", false],
    [false, "off", false],
  ]);
  expect(usePhone.getState().views).toEqual({});
});

test("a session opened for an answer stays open once its own screen shows it", async () => {
  native.setView.mockResolvedValue();
  const { hideScreen, openReadable, showScreen } = usePhone.getState();
  await showScreen(MAC, "s1", "answer");
  // The person opens the session while the answer is on its way.
  await openReadable(MAC, "s1");
  await hideScreen(MAC, "s1", "answer");
  expect(viewsAsked().at(-1)?.slice(1)).toEqual([true, "off", true]);
});

test("forgetting a computer forgets its sessions' views", async () => {
  native.setView.mockResolvedValue();
  native.forget.mockResolvedValue();
  await usePhone.getState().openReadable(MAC, "s1");
  await usePhone.getState().forget(MAC);
  expect(usePhone.getState().views).toEqual({});
});

test("entries are kept whole as Rust last sent them, for their session only", async () => {
  native.setView.mockResolvedValue();
  const { entriesChanged, openReadable } = usePhone.getState();
  await openReadable(MAC, "s1");
  entriesChanged({ hostId: MAC, sessionId: "s1", summary: ENTRIES });
  const grown = {
    ...ENTRIES,
    entries: [
      ENTRIES.entries[0],
      { done: true, kind: "claude" as const, seq: 2, text: "Looking at it" },
    ],
  };
  entriesChanged({ hostId: MAC, sessionId: "s1", summary: grown });
  expect(usePhone.getState().readable[readableKey(MAC, "s1")]).toEqual(grown);
  expect(usePhone.getState().readable[readableKey(MAC, "s2")]).toBeUndefined();
});

test("a view Rust won't take is said by the view, not as no entries", async () => {
  native.setView.mockRejectedValue(new Error("not paired"));
  await expect(usePhone.getState().openReadable(MAC, "s1")).rejects.toThrow(
    "not paired"
  );
  expect(usePhone.getState().readable[readableKey(MAC, "s1")]).toBeUndefined();
});

test("entries for a session not being read are dropped", () => {
  usePhone
    .getState()
    .entriesChanged({ hostId: MAC, sessionId: "s1", summary: ENTRIES });
  expect(usePhone.getState().readable[readableKey(MAC, "s1")]).toBeUndefined();
});

test("closing drops the entries, and keeps only why there were none", async () => {
  native.setView.mockResolvedValue();
  const { closeReadable, entriesChanged, openReadable } = usePhone.getState();
  await openReadable(MAC, "s1");
  entriesChanged({ hostId: MAC, sessionId: "s1", summary: ENTRIES });
  await closeReadable(MAC, "s1");
  expect(viewsAsked().at(-1)?.[1]).toBe(false);
  expect(usePhone.getState().readable[readableKey(MAC, "s1")]).toBeUndefined();
  await openReadable(MAC, "s1");
  const off = {
    entries: [],
    moreOlder: false,
    older: [],
    unavailable: "The Kriyon Companion is off.",
  };
  entriesChanged({ hostId: MAC, sessionId: "s1", summary: off });
  await closeReadable(MAC, "s1");
  expect(usePhone.getState().readable[readableKey(MAC, "s1")]).toEqual(off);
  // Late news from the closed read changes nothing.
  entriesChanged({ hostId: MAC, sessionId: "s1", summary: ENTRIES });
  expect(usePhone.getState().readable[readableKey(MAC, "s1")]).toEqual(off);
});

test("trying again asks Rust for the entries afresh, the session staying open", async () => {
  native.setView.mockResolvedValue();
  const { openReadable, retryReadable, showScreen } = usePhone.getState();
  await openReadable(MAC, "s1");
  await showScreen(MAC, "s1", "terminal");
  usePhone.setState({
    readable: {
      [readableKey(MAC, "s1")]: {
        entries: [],
        moreOlder: false,
        older: [],
        unavailable: "off",
      },
    },
  });
  native.setView.mockClear();
  retryReadable(MAC, "s1");
  // Off, then on: a new read, from the start.
  expect(
    viewsAsked().map(([, open, screen, entries]) => [open, screen, entries])
  ).toEqual([
    [true, "kept", false],
    [true, "kept", true],
  ]);
});

test("trying again, or leaving the session, forgets why there were none", () => {
  const off = { entries: [], moreOlder: false, older: [], unavailable: "off" };
  const key = readableKey(MAC, "s1");
  usePhone.setState({ readable: { [key]: off } });
  usePhone.getState().retryReadable(MAC, "s1");
  expect(usePhone.getState().readable[key]).toBeUndefined();
  usePhone.setState({ readable: { [key]: off } });
  usePhone.getState().forgetReadable(MAC, "s1");
  expect(usePhone.getState().readable[key]).toBeUndefined();
});

test("trying again keeps entries being read", () => {
  const key = readableKey(MAC, "s1");
  usePhone.setState({ readable: { [key]: ENTRIES } });
  usePhone.getState().retryReadable(MAC, "s1");
  expect(usePhone.getState().readable[key]).toEqual(ENTRIES);
});

test("a message goes to Claude as one compose, the computer typing it", async () => {
  native.compose.mockResolvedValue();
  await usePhone.getState().sendMessage(MAC, "s1", "run the tests");
  expect(native.compose).toHaveBeenCalledWith(MAC, "s1", "run the tests");
  expect(native.input).not.toHaveBeenCalled();
});

test("earlier output is asked of Rust, says it is coming, then is kept to show", async () => {
  let answer: (json: string) => void = () => undefined;
  native.earlierOutput.mockReturnValue(
    new Promise((resolve) => {
      answer = resolve;
    })
  );
  const asked = usePhone.getState().showEarlier(MAC, "s1");
  expect(native.earlierOutput).toHaveBeenCalledWith(MAC, "s1", false);
  expect(usePhone.getState().earlier).toEqual({
    bytes: null,
    cols: null,
    error: null,
    gettingAll: false,
    hostId: MAC,
    older: 0,
    sessionId: "s1",
  });
  answer('{"cols":120,"bytes":"b2sNCg=="}');
  await asked;
  expect(usePhone.getState().earlier).toMatchObject({
    bytes: "b2sNCg==",
    cols: 120,
    error: null,
  });
  usePhone.getState().closeEarlier();
  expect(usePhone.getState().earlier).toBeNull();
});

test("the newest earlier output says what is older, and stays while all of it comes", async () => {
  native.earlierOutput.mockResolvedValue(
    '{"cols":120,"bytes":"bmV3","older":3800000}'
  );
  await usePhone.getState().showEarlier(MAC, "s1");
  expect(usePhone.getState().earlier).toMatchObject({
    bytes: "bmV3",
    older: 3_800_000,
  });
  let answer: (json: string) => void = () => undefined;
  native.earlierOutput.mockReturnValue(
    new Promise((resolve) => {
      answer = resolve;
    })
  );
  const all = usePhone.getState().showEarlier(MAC, "s1", true);
  expect(native.earlierOutput).toHaveBeenLastCalledWith(MAC, "s1", true);
  expect(usePhone.getState().earlier).toMatchObject({
    bytes: "bmV3",
    gettingAll: true,
  });
  answer('{"cols":120,"bytes":"YWxs","older":0}');
  await all;
  expect(usePhone.getState().earlier).toMatchObject({
    bytes: "YWxs",
    gettingAll: false,
    older: 0,
  });
});

test("earlier output that didn't come says why; one come after closing is dropped", async () => {
  native.earlierOutput.mockRejectedValue(
    new Error("That computer didn't send its earlier output.")
  );
  await usePhone.getState().showEarlier(MAC, "s1");
  expect(usePhone.getState().earlier?.error).toBe(
    "That computer didn't send its earlier output."
  );
  let answer: (json: string) => void = () => undefined;
  native.earlierOutput.mockReturnValue(
    new Promise((resolve) => {
      answer = resolve;
    })
  );
  const asked = usePhone.getState().showEarlier(MAC, "s1");
  usePhone.getState().closeEarlier();
  answer('{"cols":80,"bytes":""}');
  await asked;
  expect(usePhone.getState().earlier).toBeNull();
});

test("giving back control tells Rust", async () => {
  native.giveBack.mockResolvedValue();
  await usePhone.getState().giveBack(MAC, "s1");
  expect(native.giveBack).toHaveBeenCalledWith(MAC, "s1");
});

test("alerts start as the phone left them, and turning them off tells Rust", async () => {
  native.start.mockResolvedValue("ef".repeat(32));
  native.hosts.mockResolvedValue([]);
  native.alertsOn.mockReturnValue(false);
  await usePhone.getState().start("Test phone");
  expect(usePhone.getState().alertsOn).toBe(false);
  native.setAlerts.mockResolvedValue();
  await usePhone.getState().setAlerts(true);
  expect(native.setAlerts).toHaveBeenCalledWith(true);
  expect(usePhone.getState().alertsOn).toBe(true);
});

test("alerts Rust couldn't change stay as they were, saying why", async () => {
  usePhone.setState({ alertsOn: true });
  native.setAlerts.mockRejectedValue(new Error("store locked"));
  await usePhone.getState().setAlerts(false);
  expect(usePhone.getState().alertsOn).toBe(true);
  expect(usePhone.getState().alertsError).toBe("store locked");
});
