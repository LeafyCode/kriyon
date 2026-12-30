import { beforeEach, expect, jest, test } from "@jest/globals";
import {
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react-native";
import { Linking, StyleSheet } from "react-native";
import {
  KriyonNative,
  type PhoneRelay,
} from "../../modules/kriyon-native/index.ts";
import { usePhone } from "../state/phone.ts";
import { useRelay } from "../state/relay.ts";
import { RelayOffer, RelaySection } from "./RelaySection.tsx";

jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: {
    relay: jest.fn(),
    relayAccount: jest.fn(),
    relayCancelSignIn: jest.fn(() => Promise.resolve()),
    relaySetOn: jest.fn(),
    relaySignIn: jest.fn(),
    relaySignInThrough: jest.fn(),
    pairByAccount: jest.fn(),
    finishPairing: jest.fn(),
    hosts: jest.fn(),
    relaySignOut: jest.fn(),
    relayWaitSignIn: jest.fn(),
  },
}));

const SAME_ACCOUNT = /Sign in with the same account on your computer\./;
const MANAGED_THERE = /^Subscriptions are managed on your computer\./;
const native = jest.mocked(KriyonNative);
const BUY = /Subscribe|Manage/;
const TRIAL = /^Free trial until /;
const ACTIVE = /^Active, renews automatically/;
const PACKAGE_LIMIT = /in your package/;

const view = (over: Partial<PhoneRelay> = {}): PhoneRelay => ({
  available: true,
  on: false,
  passExpiresAt: null,
  problem: null,
  signedIn: false,
  signIn: null,
  ...over,
});

const MAC = "ab".repeat(32);

/** The phone paired with "Studio", connected there as `role`. */
function connectedTo(role: "controller" | "viewer") {
  usePhone.setState({
    hosts: [
      { addrs: [], hostId: MAC, name: "Studio", pairedAtMs: 0, relayUrl: null },
    ],
    states: {
      [MAC]: {
        hostId: MAC,
        hostName: "Studio",
        link: "connected",
        mayStart: true,
        projects: [],
        refused: null,
        role,
        sessions: [],
      },
    },
  });
}

beforeEach(() => {
  jest.clearAllMocks();
  useRelay.setState(useRelay.getInitialState());
  usePhone.setState(usePhone.getInitialState());
});

test("with a computer connected, the phone signs in through it", async () => {
  connectedTo("controller");
  native.relay.mockResolvedValue(view());
  native.relaySignInThrough.mockResolvedValue("signedIn");
  await render(<RelaySection />);
  await fireEvent.press(
    await screen.findByRole("button", { name: "Sign in with Studio" })
  );
  expect(native.relaySignInThrough).toHaveBeenCalledWith(MAC);
  expect(native.relaySignIn).not.toHaveBeenCalled();
  expect(
    screen.getByRole("button", { name: "Use the browser instead" })
  ).toBeOnTheScreen();
});

test("a computer that says no, or isn't signed in, says so in plain words", async () => {
  connectedTo("controller");
  native.relay.mockResolvedValue(view());
  native.relaySignInThrough.mockResolvedValue("computerSignedOut");
  await render(<RelaySection />);
  await fireEvent.press(
    await screen.findByRole("button", { name: "Sign in with Studio" })
  );
  expect(
    await screen.findByText(
      "Studio isn't signed in to our relay. Set it up there first, or use the browser."
    )
  ).toBeOnTheScreen();
  native.relaySignInThrough.mockResolvedValue("declined");
  await fireEvent.press(
    screen.getByRole("button", { name: "Sign in with Studio" })
  );
  expect(
    await screen.findByText("Not signed in: it was turned down on Studio.")
  ).toBeOnTheScreen();
});

test("a viewer can't sign in through its computer, so only the browser is offered", async () => {
  connectedTo("viewer");
  native.relay.mockResolvedValue(view());
  await render(<RelaySection />);
  expect(
    await screen.findByRole("button", { name: "Sign in" })
  ).toBeOnTheScreen();
  expect(
    screen.queryByRole("button", { name: "Sign in with Studio" })
  ).toBeNull();
});

test("a build without a relay shows nothing of it", async () => {
  native.relay.mockResolvedValue(view({ available: false }));
  await render(<RelaySection />);
  await waitFor(() => expect(native.relay).toHaveBeenCalled());
  expect(screen.queryByText("Our relay")).toBeNull();
});

test("signing in shows the code, opens the browser and waits", async () => {
  const opened = jest
    .spyOn(Linking, "openURL")
    .mockResolvedValue(true as never);
  native.relay.mockResolvedValue(view());
  native.relaySignIn.mockResolvedValue({
    userCode: "ABCD1234",
    verificationUri: "https://web.test/device",
    verificationUriComplete: "https://web.test/device?code=ABCD1234",
  });
  native.relayWaitSignIn.mockReturnValue(new Promise(() => undefined));
  await render(<RelaySection />);
  await fireEvent.press(await screen.findByRole("button", { name: "Sign in" }));
  expect(await screen.findByText("ABCD1234")).toBeOnTheScreen();
  expect(opened).toHaveBeenCalledWith("https://web.test/device?code=ABCD1234");
  expect(native.relayWaitSignIn).toHaveBeenCalled();
  expect(screen.getByText(SAME_ACCOUNT)).toBeOnTheScreen();
});

test("signed in, it shows the subscription only, with no way to buy", async () => {
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 10,
    newDeviceLimitReached: false,
    devices: [],
    onTrial: false,
    paidUntil: null,
    state: null,
  });
  await render(<RelaySection />);
  expect(
    await screen.findByText("No subscription, and no seat from a team.")
  ).toBeOnTheScreen();
  expect(screen.queryByText(BUY)).toBeNull();
  expect(screen.getByText(MANAGED_THERE)).toBeOnTheScreen();
});

test("a free trial reads as a trial, not as paid", async () => {
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 10,
    devices: [],
    newDeviceLimitReached: false,
    onTrial: true,
    paidUntil: "2027-11-14T00:00:00Z",
    state: "active",
  });
  await render(<RelaySection />);
  expect(await screen.findByText(TRIAL)).toBeOnTheScreen();
  expect(screen.queryByText(ACTIVE)).toBeNull();
});

test("the devices used are out of the package's own limit, and both limits show", async () => {
  const device = (n: number) => ({
    deviceId: `d${n}`,
    deviceKey: String(n).repeat(64),
    lastPassAt: null,
    name: `Phone ${n}`,
    platform: "ios",
    thisPhone: n === 1,
  });
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 25,
    devices: [device(1), device(2)],
    newDeviceLimitReached: false,
    onTrial: false,
    paidUntil: "2027-11-14T00:00:00Z",
    state: "active",
  });
  await render(<RelaySection />);
  expect(await screen.findByText("2 of 25 devices.")).toBeOnTheScreen();
  expect(screen.queryByText(PACKAGE_LIMIT)).toBeNull();

  // At the package's limit, and past the day's limit on new devices: each in
  // its own words, with the package's number.
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 2,
    devices: [device(1), device(2)],
    newDeviceLimitReached: true,
    onTrial: false,
    paidUntil: "2027-11-14T00:00:00Z",
    state: "active",
  });
  await useRelay.getState().load();
  expect(
    await screen.findByText(
      "You've used all 2 devices in your package. Remove one to add another. Need more than 2 devices per person? Contact us."
    )
  ).toBeOnTheScreen();
  expect(
    screen.getByText("You've added 30 devices today. Try again tomorrow.")
  ).toBeOnTheScreen();

  // A package with no limit says so.
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: null,
    devices: [device(1), device(2)],
    newDeviceLimitReached: false,
    onTrial: false,
    paidUntil: "2027-11-14T00:00:00Z",
    state: "active",
  });
  await useRelay.getState().load();
  expect(
    await screen.findByText("2 devices. Your package sets no limit.")
  ).toBeOnTheScreen();
});

test("a limit the account shows is over is no longer said", async () => {
  native.relay
    .mockResolvedValueOnce(
      view({ on: true, problem: "Try again tomorrow.", signedIn: true })
    )
    .mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 10,
    devices: [],
    newDeviceLimitReached: false,
    onTrial: false,
    paidUntil: "2027-11-14T00:00:00Z",
    state: "active",
  });
  await render(<RelaySection />);
  expect(await screen.findByText("0 of 10 devices.")).toBeOnTheScreen();
  await waitFor(() =>
    expect(screen.queryByText("Try again tomorrow.")).toBeNull()
  );
});

test("a phone removed from the relay account is shown signed out, to sign in again", async () => {
  // Removing a device also ends its sign-in: the next call answers
  // "Sign in again", and Rust forgets the token.
  native.relay
    .mockResolvedValueOnce(view({ on: true, signedIn: true }))
    .mockResolvedValue(view({ on: true, problem: "Sign in again" }));
  native.relayAccount.mockRejectedValue(new Error("Sign in again"));
  await render(<RelaySection />);
  expect(
    await screen.findByRole("button", { name: "Sign in" })
  ).toBeOnTheScreen();
  expect(screen.getByText("Sign in again")).toBeOnTheScreen();
  expect(screen.queryByRole("switch", { name: "Our relay" })).toBeNull();
});

test("a long subscription line can't squeeze its label to nothing", async () => {
  // Seen on Android: the label had `flex: 1` (no width of its own), the
  // long line took the whole row, and the label wrapped one letter per line
  // into a tall, empty-looking box.
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 10,
    newDeviceLimitReached: false,
    devices: [],
    onTrial: false,
    paidUntil: "2027-11-14T00:00:00Z",
    state: "active",
  });
  await render(<RelaySection />);
  const line = await screen.findByText(ACTIVE);
  const label = StyleSheet.flatten(
    screen.getByText("Subscription").props.style
  );
  expect(label.flexShrink).toBe(0);
  expect(label.flex).toBeUndefined();
  expect(StyleSheet.flatten(line.props.style).flex).toBe(1);
});

test("turning the relay off asks Rust, and a refusal shows in its words", async () => {
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 10,
    newDeviceLimitReached: false,
    devices: [],
    onTrial: false,
    paidUntil: null,
    state: null,
  });
  native.relaySetOn.mockRejectedValue(
    new Error("Our relay needs a subscription")
  );
  await render(<RelaySection />);
  await fireEvent(
    await screen.findByRole("switch", { name: "Our relay" }),
    "valueChange",
    false
  );
  expect(native.relaySetOn).toHaveBeenCalledWith(false);
  expect(
    await screen.findByText("Our relay needs a subscription")
  ).toBeOnTheScreen();
});

test("a waiting sign-in can be cancelled or its page opened again", async () => {
  const opened = jest
    .spyOn(Linking, "openURL")
    .mockResolvedValue(true as never);
  native.relay.mockResolvedValue(
    view({
      signIn: {
        userCode: "ABCD1234",
        verificationUri: "https://web.test/device",
        verificationUriComplete: "https://web.test/device?code=ABCD1234",
      },
    })
  );
  await render(<RelaySection />);
  await fireEvent.press(
    await screen.findByRole("button", { name: "Open the page again" })
  );
  expect(opened).toHaveBeenCalledWith("https://web.test/device?code=ABCD1234");
  native.relay.mockResolvedValue(view());
  await fireEvent.press(screen.getByRole("button", { name: "Cancel" }));
  expect(native.relayCancelSignIn).toHaveBeenCalled();
  expect(
    await screen.findByRole("button", { name: "Sign in" })
  ).toBeOnTheScreen();
});

test("a sign-in page that isn't https is never opened, and the person is told", async () => {
  const opened = jest
    .spyOn(Linking, "openURL")
    .mockResolvedValue(true as never);
  native.relay.mockResolvedValue(
    view({
      signIn: {
        userCode: "ABCD1234",
        verificationUri: "https://web.test/device",
        verificationUriComplete: "intent://web.test/device#Intent;end",
      },
    })
  );
  await render(<RelaySection />);
  await fireEvent.press(
    await screen.findByRole("button", { name: "Open the page again" })
  );
  expect(
    await screen.findByText(
      "The sign-in page couldn't be opened. Cancel, then sign in again."
    )
  ).toBeOnTheScreen();
  expect(opened).not.toHaveBeenCalled();
});

test("turning the relay on reads the account again; a reload keeps the old until the new comes", async () => {
  const account = {
    blocked: false,
    deviceLimit: 10,
    newDeviceLimitReached: false,
    devices: [],
    onTrial: false,
    paidUntil: null,
    state: null,
  };
  native.relay.mockResolvedValue(view({ signedIn: true }));
  native.relayAccount.mockResolvedValue(account);
  native.relaySetOn.mockResolvedValue(view({ on: true, signedIn: true }));
  await render(<RelaySection />);
  await screen.findByText("No subscription, and no seat from a team.");
  native.relayAccount.mockResolvedValue({
    ...account,
    state: "active",
    onTrial: false,
    paidUntil: "2026-12-13T00:00:00.000Z",
  });
  await fireEvent(
    screen.getByRole("switch", { name: "Our relay" }),
    "valueChange",
    true
  );
  expect(await screen.findByText(ACTIVE)).toBeOnTheScreen();
  native.relayAccount.mockRejectedValue(
    new Error("Can't reach our relay's service")
  );
  await useRelay.getState().load();
  expect(screen.getByText(ACTIVE)).toBeOnTheScreen();
});

test("right after pairing, a signed-out phone is offered the computer's relay", async () => {
  connectedTo("controller");
  native.relay.mockResolvedValue(view());
  await render(<RelayOffer hostId={MAC} />);
  expect(
    await screen.findByRole("button", { name: "Sign in with Studio" })
  ).toBeOnTheScreen();
});

test("the offer after pairing names the computer just paired, not another one connected", async () => {
  connectedTo("controller");
  const pc = "cd".repeat(32);
  const studio = usePhone.getState();
  usePhone.setState({
    hosts: [
      ...studio.hosts,
      { addrs: [], hostId: pc, name: "Desk", pairedAtMs: 1, relayUrl: null },
    ],
    states: {
      ...studio.states,
      [pc]: { ...studio.states[MAC], hostId: pc, hostName: "Desk" },
    },
  });
  native.relay.mockResolvedValue(view());
  native.relaySignInThrough.mockResolvedValue("signedIn");
  await render(<RelayOffer hostId={pc} />);
  await fireEvent.press(
    await screen.findByRole("button", { name: "Sign in with Desk" })
  );
  expect(native.relaySignInThrough).toHaveBeenCalledWith(pc);
});

test("with two computers connected, the one on a relay is asked to sign the phone in", async () => {
  connectedTo("controller");
  const pc = "cd".repeat(32);
  const studio = usePhone.getState();
  usePhone.setState({
    hosts: [
      ...studio.hosts,
      {
        addrs: [],
        hostId: pc,
        name: "Desk",
        pairedAtMs: 1,
        relayUrl: "https://relay.example.test/",
      },
    ],
    states: {
      ...studio.states,
      [pc]: { ...studio.states[MAC], hostId: pc, hostName: "Desk" },
    },
  });
  native.relay.mockResolvedValue(view());
  await render(<RelaySection />);
  expect(
    await screen.findByRole("button", { name: "Sign in with Desk" })
  ).toBeOnTheScreen();
});

test("a phone already signed in, or a build with no relay, is offered nothing", async () => {
  connectedTo("controller");
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  await render(<RelayOffer hostId={MAC} />);
  await waitFor(() => expect(native.relay).toHaveBeenCalled());
  expect(
    screen.queryByRole("button", { name: "Sign in with Studio" })
  ).toBeNull();
});

test("a computer on the relay account that isn't paired here can be paired without a QR code", async () => {
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 10,
    newDeviceLimitReached: false,
    devices: [
      {
        deviceId: "d1",
        deviceKey: MAC,
        lastPassAt: null,
        name: "Studio",
        platform: "macos",
        thisPhone: false,
      },
      {
        deviceId: "d2",
        deviceKey: "ef".repeat(32),
        lastPassAt: null,
        name: "This phone",
        platform: "ios",
        thisPhone: true,
      },
    ],
    onTrial: false,
    paidUntil: "2027-11-29T00:00:00.000Z",
    state: "active",
  });
  native.pairByAccount.mockResolvedValue(
    JSON.stringify({ code: "482913", expiresAtMs: null, role: "controller" })
  );
  native.finishPairing.mockReturnValue(new Promise(() => undefined));
  await render(<RelaySection />);
  await fireEvent.press(
    await screen.findByRole("button", { name: "Pair with Studio" })
  );
  expect(native.pairByAccount).toHaveBeenCalledWith(MAC);
  expect(usePhone.getState().screen).toEqual({ kind: "pair" });
  await waitFor(() =>
    expect(usePhone.getState().pairing).toMatchObject({
      code: "482913",
      phase: "code",
    })
  );
  // A phone is never offered: only computers.
  expect(
    screen.queryByRole("button", { name: "Pair with This phone" })
  ).toBeNull();
});

test("two computers of one name on the account say when each last used the relay", async () => {
  // Seen on a real phone: "Pair with DESKTOP-MC19178" twice (an old
  // install on the same PC), and nothing to tell which was which.
  jest.useFakeTimers({ now: Date.parse("2026-12-06T15:00:00.000Z") });
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 10,
    newDeviceLimitReached: false,
    devices: [
      {
        deviceId: "d1",
        deviceKey: MAC,
        lastPassAt: "2026-12-04T15:00:00.000Z",
        name: "Studio",
        platform: "windows",
        thisPhone: false,
      },
      {
        deviceId: "d2",
        deviceKey: "cd".repeat(32),
        lastPassAt: "2026-12-06T14:55:00.000Z",
        name: "Studio",
        platform: "windows",
        thisPhone: false,
      },
    ],
    onTrial: false,
    paidUntil: null,
    state: "active",
  });
  try {
    await render(<RelaySection />);
    expect(
      await screen.findByRole("button", {
        name: "Pair with Studio, used 2 days ago",
      })
    ).toBeOnTheScreen();
    expect(
      screen.getByRole("button", { name: "Pair with Studio, used 5m ago" })
    ).toBeOnTheScreen();
  } finally {
    jest.useRealTimers();
  }
});

test("a computer already paired here isn't offered again", async () => {
  connectedTo("controller");
  native.relay.mockResolvedValue(view({ on: true, signedIn: true }));
  native.relayAccount.mockResolvedValue({
    blocked: false,
    deviceLimit: 10,
    newDeviceLimitReached: false,
    devices: [
      {
        deviceId: "d1",
        deviceKey: MAC,
        lastPassAt: null,
        name: "Studio",
        platform: "macos",
        thisPhone: false,
      },
    ],
    onTrial: false,
    paidUntil: null,
    state: "active",
  });
  await render(<RelaySection />);
  await screen.findByText("Subscription");
  expect(screen.queryByRole("button", { name: "Pair with Studio" })).toBeNull();
});

test("while the computer is asked, the phone shows the code the computer asks to check", async () => {
  connectedTo("controller");
  const waiting = view({
    signIn: {
      userCode: "53QL9ACT",
      verificationUri: "https://web.test/device",
      verificationUriComplete: "https://web.test/device?code=53QL9ACT",
    },
  });
  native.relay.mockResolvedValueOnce(view()).mockResolvedValue(waiting);
  native.relaySignInThrough.mockReturnValue(new Promise(() => undefined));
  await render(<RelaySection />);
  await fireEvent.press(
    await screen.findByRole("button", { name: "Sign in with Studio" })
  );
  expect(
    await screen.findByText("Say yes on Studio. Check it shows this code:")
  ).toBeOnTheScreen();
  expect(await screen.findByText("53QL9ACT")).toBeOnTheScreen();
});
