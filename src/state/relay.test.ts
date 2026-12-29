import { beforeEach, expect, test, vi } from "vitest";
import {
  type RelayAccount,
  type RelayView,
  relayAccount,
  relayRemoveDevice,
  relaySetEnabled,
  relaySignIn,
  relayThisDevice,
  relayView,
} from "../ipc/bridge.ts";
import {
  consentLines,
  paid,
  RELAY_CONSENT_LINE,
  subscribeLabel,
  subscriptionLine,
  useRelay,
} from "./relay.ts";
import { CONSENT_LINES } from "./remote.ts";

vi.mock("../ipc/bridge.ts", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../ipc/bridge.ts")>()),
  relayAccount: vi.fn(),
  relayRemoveDevice: vi.fn(),
  relaySetEnabled: vi.fn(),
  relaySignIn: vi.fn(),
  relayThisDevice: vi.fn(),
  relayView: vi.fn(),
}));

const ACTIVE = /^Active, renews automatically\. Paid until/;
const DECLINED = /renewal payment was declined/;
const CANCELED = /^Canceled\. Paid time until .* still counts\./;

const view = (over: Partial<RelayView> = {}): RelayView => ({
  available: true,
  on: false,
  passExpiresAt: null,
  problem: null,
  problemKind: null,
  signedIn: false,
  signIn: null,
  accountRead: "open",
  ...over,
});

const account = (
  subscription: RelayAccount["subscription"] = null
): RelayAccount => ({
  blocked: false,
  deviceLimit: 10,
  newDeviceLimitReached: false,
  devices: [
    {
      deviceId: "d1",
      deviceKey: "ab".repeat(32),
      name: "Mac",
      platform: "macos",
    },
  ],
  subscription,
});

beforeEach(() => {
  vi.resetAllMocks();
  useRelay.setState({
    account: null,
    error: null,
    thisDeviceKey: null,
    view: null,
    watchUntil: null,
  });
});

test("the consent screen names the relay only while it is on", () => {
  expect(consentLines(false)).toEqual(CONSENT_LINES);
  expect(consentLines(true)).toEqual([...CONSENT_LINES, RELAY_CONSENT_LINE]);
  expect(RELAY_CONSENT_LINE).toContain(
    "Through our relay, traffic passes a server that can't read it"
  );
});

test("each subscription state reads in plain words", () => {
  const paid = (state: NonNullable<RelayAccount["subscription"]>["state"]) =>
    subscriptionLine(
      account({ paidUntil: "2026-12-13T00:00:00.000Z", plan: "monthly", state })
    );
  expect(subscriptionLine(account())).toBe(
    "No subscription, and no seat from a team."
  );
  expect(paid("pending")).toBe("A first payment is waiting to be confirmed.");
  expect(paid("active")).toMatch(ACTIVE);
  expect(paid("past_due")).toMatch(DECLINED);
  expect(paid("canceled")).toMatch(CANCELED);
  expect(paid("expired")).toBe(
    "Ended: the renewal failed, or the paid time ran out after a cancel."
  );
  expect(subscriptionLine({ ...account(), blocked: true })).toBe(
    "Relay access is suspended for this account."
  );
});

test("a declined renewal no longer counts as paid", () => {
  const at = (state: NonNullable<RelayAccount["subscription"]>["state"]) =>
    paid(
      account({ paidUntil: "2026-12-13T00:00:00.000Z", plan: "monthly", state })
    );
  expect(at("active")).toBe(true);
  // Cancelled with paid time left; once that runs out the state is expired.
  expect(at("canceled")).toBe(true);
  // A declined renewal ends relay access until it is paid: no days of grace.
  expect(at("past_due")).toBe(false);
  expect(at("expired")).toBe(false);
  expect(at("pending")).toBe(false);
  // No seat: never subscribed, or a team took it back.
  expect(paid(account())).toBe(false);
  expect(
    paid({
      ...account({ paidUntil: "x", plan: "monthly", state: "active" }),
      blocked: true,
    })
  ).toBe(false);
});

test("a call that signed this computer out shows it signed out", async () => {
  // Removed from the relay account on another device: its sign-in is ended
  // too, so the account read answers "Sign in again".
  vi.mocked(relayView)
    .mockResolvedValueOnce(view({ on: true, signedIn: true }))
    .mockResolvedValue(view({ on: true, problem: "Sign in again" }));
  vi.mocked(relayAccount).mockRejectedValue("Sign in again");
  vi.mocked(relayThisDevice).mockResolvedValue({ deviceKey: "ab".repeat(32) });
  await useRelay.getState().load();
  const state = useRelay.getState();
  expect(state.error).toBe("Sign in again");
  expect(state.view?.signedIn).toBe(false);
  expect(state.account).toBeNull();
});

const subscribed = (state: "active" | "past_due" | "expired") =>
  account({ paidUntil: "2026-12-13T00:00:00.000Z", plan: "monthly", state });

test("removing this computer from the account forgets the account's devices", async () => {
  useRelay.setState({
    account: subscribed("active"),
    view: view({ on: true, signedIn: true }),
  });
  vi.mocked(relayRemoveDevice).mockResolvedValue(undefined);
  vi.mocked(relayAccount).mockRejectedValue("Sign in again");
  vi.mocked(relayView).mockResolvedValue(view({ problem: "Sign in again" }));
  await useRelay.getState().removeDevice("d1");
  expect(useRelay.getState().view?.signedIn).toBe(false);
  expect(useRelay.getState().account).toBeNull();
});

test("removing a device reads the relay again, so a limit it freed is no longer said", async () => {
  useRelay.setState({
    account: subscribed("active"),
    view: view({ problem: "You've used all 2 devices", signedIn: true }),
  });
  vi.mocked(relayRemoveDevice).mockResolvedValue(undefined);
  vi.mocked(relayAccount).mockResolvedValue(subscribed("active"));
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  await useRelay.getState().removeDevice("d2");
  expect(useRelay.getState().view?.problem).toBeNull();
});

test("a load shows the problem as it stands after the account was read", async () => {
  vi.mocked(relayView)
    .mockResolvedValueOnce(view({ problem: "Try tomorrow", signedIn: true }))
    .mockResolvedValue(view({ signedIn: true }));
  vi.mocked(relayAccount).mockResolvedValue(subscribed("active"));
  vi.mocked(relayThisDevice).mockResolvedValue({ deviceKey: "ab".repeat(32) });
  await useRelay.getState().load();
  expect(useRelay.getState().view?.problem).toBeNull();
});

test("a new subscription turns the relay on; a renewal that went through after all doesn't", async () => {
  vi.mocked(relayAccount).mockResolvedValue(subscribed("active"));
  vi.mocked(relayThisDevice).mockResolvedValue({ deviceKey: "ab".repeat(32) });
  vi.mocked(relayView).mockResolvedValue(view({ on: true, signedIn: true }));
  vi.mocked(relaySetEnabled).mockResolvedValue(
    view({ on: true, signedIn: true })
  );

  // The person turned it off, then a renewal was declined and later paid.
  useRelay.setState({
    account: subscribed("past_due"),
    view: view({ signedIn: true }),
  });
  await useRelay.getState().recheck();
  expect(relaySetEnabled).not.toHaveBeenCalled();
  expect(useRelay.getState().account?.subscription?.state).toBe("active");

  useRelay.setState({
    account: subscribed("expired"),
    view: view({ signedIn: true }),
  });
  await useRelay.getState().recheck();
  expect(relaySetEnabled).toHaveBeenCalledWith(true);
});

test("told to slow down, it stops checking for the subscription", async () => {
  const waiting = Date.now() + 60_000;
  useRelay.setState({
    account: account(),
    view: view({ signedIn: true }),
    watchUntil: waiting,
  });
  // A failed connection is no reason to stop.
  vi.mocked(relayAccount).mockRejectedValue("Can't reach our relay's service");
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  await useRelay.getState().recheck();
  expect(useRelay.getState().watchUntil).toBe(waiting);

  vi.mocked(relayView).mockResolvedValue(
    view({ signedIn: true, accountRead: "slowDown" })
  );
  await useRelay.getState().recheck();
  expect(useRelay.getState().watchUntil).toBeNull();
});

test("an older limit still shown doesn't end the wait for the subscription", async () => {
  const waiting = Date.now() + 60_000;
  const limited = view({
    problem: "Too many tries. Try again later",
    problemKind: "api",
    signedIn: true,
  });
  useRelay.setState({
    account: account(),
    view: limited,
    watchUntil: waiting,
  });
  // Removing a device was refused a while ago; this read is answered.
  vi.mocked(relayAccount).mockResolvedValue(account());
  vi.mocked(relayView).mockResolvedValue(limited);
  await useRelay.getState().recheck();
  expect(useRelay.getState().watchUntil).toBe(waiting);
});

test("an answered read ends an old order to slow down, with no problem shown", async () => {
  const waiting = Date.now() + 60_000;
  useRelay.setState({
    account: account(),
    view: view({ accountRead: "slowDown", signedIn: true }),
    watchUntil: waiting,
  });
  vi.mocked(relayAccount).mockResolvedValue(account());
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  await useRelay.getState().recheck();
  expect(useRelay.getState().view?.accountRead).toBe("open");
  expect(useRelay.getState().watchUntil).toBe(waiting);
});

test("the website button subscribes when there is nothing to manage", () => {
  expect(subscribeLabel(null)).toBe("Subscribe");
  expect(subscribeLabel(account())).toBe("Subscribe");
  expect(
    subscribeLabel(
      account({ paidUntil: "x", plan: "monthly", state: "expired" })
    )
  ).toBe("Subscribe");
  expect(
    subscribeLabel(
      account({ paidUntil: "x", plan: "monthly", state: "active" })
    )
  ).toBe("Manage subscription");
});

test("loading signed in reads the account and this computer's key", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  vi.mocked(relayAccount).mockResolvedValue(account());
  vi.mocked(relayThisDevice).mockResolvedValue({ deviceKey: "ab".repeat(32) });
  await useRelay.getState().load();
  const state = useRelay.getState();
  expect(state.account?.devices[0]?.name).toBe("Mac");
  expect(state.thisDeviceKey).toBe("ab".repeat(32));
});

test("loading signed out asks the account nothing", async () => {
  vi.mocked(relayView).mockResolvedValue(view());
  await useRelay.getState().load();
  expect(relayAccount).not.toHaveBeenCalled();
  expect(useRelay.getState().account).toBeNull();
});

test("a refusal shows in the contract's words", async () => {
  vi.mocked(relaySetEnabled).mockRejectedValue(
    "Our relay needs a subscription"
  );
  await useRelay.getState().setOn(true);
  expect(useRelay.getState().error).toBe("Our relay needs a subscription");
});

test("signing in shows the code at once", async () => {
  vi.mocked(relaySignIn).mockResolvedValue({
    userCode: "ABCD1234",
    verificationUri: "https://web.test/device",
    verificationUriComplete: "https://web.test/device?code=ABCD1234",
  });
  vi.mocked(relayView).mockResolvedValue(
    view({
      signIn: {
        userCode: "ABCD1234",
        verificationUri: "https://web.test/device",
        verificationUriComplete: "https://web.test/device?code=ABCD1234",
      },
    })
  );
  await useRelay.getState().signIn();
  expect(useRelay.getState().view?.signIn?.userCode).toBe("ABCD1234");
});

test("removing a device reads the account again", async () => {
  vi.mocked(relayRemoveDevice).mockResolvedValue();
  vi.mocked(relayAccount).mockResolvedValue({ ...account(), devices: [] });
  await useRelay.getState().removeDevice("d1");
  expect(relayRemoveDevice).toHaveBeenCalledWith("d1");
  expect(useRelay.getState().account?.devices).toEqual([]);
});

test("turning the relay on reads the account again, with this device", async () => {
  vi.mocked(relaySetEnabled).mockResolvedValue(
    view({ on: true, signedIn: true })
  );
  vi.mocked(relayAccount).mockResolvedValue(account());
  vi.mocked(relayThisDevice).mockResolvedValue({ deviceKey: "ab".repeat(32) });
  await useRelay.getState().setOn(true);
  expect(relayAccount).toHaveBeenCalled();
  expect(useRelay.getState().account?.devices).toHaveLength(1);
});

test("an account that can't be read is not shown from before", async () => {
  useRelay.setState({ account: account() });
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  vi.mocked(relayAccount).mockRejectedValue("Can't reach our relay's service");
  vi.mocked(relayThisDevice).mockResolvedValue({ deviceKey: "ab".repeat(32) });
  await useRelay.getState().load();
  expect(useRelay.getState().account).toBeNull();
});
