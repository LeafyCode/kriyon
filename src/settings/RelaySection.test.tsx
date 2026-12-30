import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import {
  type RelayAccount,
  type RelayView,
  relayAccount,
  relayOpenSignInPage,
  relayOpenSubscriptions,
  relayRemoveDevice,
  relaySetEnabled,
  relaySignIn,
  relayThisDevice,
  relayView,
} from "../ipc/bridge.ts";
import { SAME_ACCOUNT_NOTE, useRelay } from "../state/relay.ts";
import { copyText } from "../ui/copyText.ts";
import { RelaySection } from "./RelaySection.tsx";

vi.mock("../ui/copyText.ts", () => ({ copyText: vi.fn() }));

vi.mock("../ipc/bridge.ts", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../ipc/bridge.ts")>()),
  onRelayChanged: vi.fn(() => Promise.resolve(() => undefined)),
  relayAccount: vi.fn(),
  relayCancelSignIn: vi.fn(),
  relayOpenSignInPage: vi.fn(),
  relayOpenSubscriptions: vi.fn(),
  relayRemoveDevice: vi.fn(),
  relaySetEnabled: vi.fn(),
  relaySignIn: vi.fn(),
  relaySignOut: vi.fn(),
  relayThisDevice: vi.fn(),
  relayView: vi.fn(),
}));

const MINE = "ab".repeat(32);
const ACTIVE = /^Active, renews automatically/;
const THIS_MAC = /This Mac \(this computer\)/;
const PHONE = /^Phone/;
const PACKAGE_LIMIT = /in your package/;
const GO_THROUGH = /go through our relay/;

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

const account: RelayAccount = {
  blocked: false,
  deviceLimit: 10,
  newDeviceLimitReached: false,
  devices: [
    { deviceId: "d1", deviceKey: MINE, name: "This Mac", platform: "macos" },
    {
      deviceId: "d2",
      deviceKey: "cd".repeat(32),
      name: "Phone",
      platform: "ios",
    },
  ],
  mayUse: true,
  subscription: {
    onTrial: false,
    paidUntil: "2026-12-13T00:00:00.000Z",
    plan: "monthly",
    state: "active",
  },
};

beforeEach(() => {
  vi.resetAllMocks();
  useRelay.setState({
    account: null,
    error: null,
    thisDeviceKey: null,
    view: null,
  });
  vi.mocked(relayThisDevice).mockResolvedValue({ deviceKey: MINE });
  vi.mocked(relayAccount).mockResolvedValue(account);
});

test("a build without a relay shows nothing of it", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ available: false }));
  const { container } = render(<RelaySection />);
  await waitFor(() => expect(relayView).toHaveBeenCalled());
  expect(container).toBeEmptyDOMElement();
});

test("signed out, it offers the device sign-in and says the same-account rule", async () => {
  vi.mocked(relayView).mockResolvedValue(view());
  vi.mocked(relaySignIn).mockResolvedValue({
    userCode: "ABCD1234",
    verificationUri: "https://web.test/device",
    verificationUriComplete: "https://web.test/device?code=ABCD1234",
  });
  render(<RelaySection />);
  expect(await screen.findByText(SAME_ACCOUNT_NOTE)).toBeInTheDocument();
  vi.mocked(relayView).mockResolvedValue(
    view({
      signIn: {
        userCode: "ABCD1234",
        verificationUri: "https://web.test/device",
        verificationUriComplete: "https://web.test/device?code=ABCD1234",
      },
    })
  );
  fireEvent.click(screen.getByRole("button", { name: "Set up our relay" }));
  expect(await screen.findByText("ABCD1234")).toBeInTheDocument();
  expect(screen.getByText("https://web.test/device")).toBeInTheDocument();

  // The code can be copied, and the page opened again.
  fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
  expect(copyText).toHaveBeenCalledWith("ABCD1234", "code");
  fireEvent.click(screen.getByRole("button", { name: "Open the page again" }));
  await waitFor(() => expect(relayOpenSignInPage).toHaveBeenCalled());
});

test("a code that ran out offers a new one", async () => {
  vi.mocked(relayView).mockResolvedValue(
    // Rust says the code ran out; the words beside it are free to change.
    view({
      problem: "The code is no longer good",
      problemKind: "signInExpired",
    })
  );
  vi.mocked(relaySignIn).mockResolvedValue({
    userCode: "NEWCODE1",
    verificationUri: "https://web.test/device",
    verificationUriComplete: "https://web.test/device?code=NEWCODE1",
  });
  render(<RelaySection />);
  fireEvent.click(
    await screen.findByRole("button", { name: "Get a new code" })
  );
  await waitFor(() => expect(relaySignIn).toHaveBeenCalled());
});

test("signed in without a subscription, it offers to subscribe and turns on once paid", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  vi.mocked(relayAccount).mockResolvedValue({
    ...account,
    mayUse: false,
    subscription: null,
  });
  vi.mocked(relaySetEnabled).mockResolvedValue(
    view({ on: true, signedIn: true })
  );
  render(<RelaySection />);
  expect(
    await screen.findByText(
      "Kriyon turns the relay on as soon as your subscription starts."
    )
  ).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Subscribe" }));
  expect(relayOpenSubscriptions).toHaveBeenCalled();
  expect(relaySetEnabled).not.toHaveBeenCalled();

  // Back from the website, paid: the relay turns on by itself.
  vi.mocked(relayAccount).mockResolvedValue(account);
  fireEvent.focus(window);
  await waitFor(() => expect(relaySetEnabled).toHaveBeenCalledWith(true));
});

test("signed in, it shows the subscription, the devices and this computer", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  render(<RelaySection />);
  expect(await screen.findByText(ACTIVE)).toBeInTheDocument();
  expect(screen.getByText(THIS_MAC)).toBeInTheDocument();
  expect(screen.getByText(PHONE)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Manage subscription" }));
  expect(relayOpenSubscriptions).toHaveBeenCalled();
});

test("the device count is out of the package's own limit", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ on: true, signedIn: true }));
  vi.mocked(relayAccount).mockResolvedValue({ ...account, deviceLimit: 25 });
  render(<RelaySection />);
  expect(await screen.findByText("2 of 25 devices.")).toBeInTheDocument();
  expect(screen.queryByText(PACKAGE_LIMIT)).not.toBeInTheDocument();
});

test("a package with no device limit says so", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ on: true, signedIn: true }));
  vi.mocked(relayAccount).mockResolvedValue({ ...account, deviceLimit: null });
  render(<RelaySection />);
  expect(
    await screen.findByText("2 devices. Your package sets no limit.")
  ).toBeInTheDocument();
});

test("on with a declined renewal, the switch doesn't claim the relay works", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ on: true, signedIn: true }));
  vi.mocked(relayAccount).mockResolvedValue({
    ...account,
    mayUse: false,
    subscription: {
      onTrial: false,
      paidUntil: "2026-12-13T00:00:00.000Z",
      plan: "monthly",
      state: "past_due",
    },
  });
  render(<RelaySection />);
  expect(
    await screen.findByText(
      "On, but it can't be used until the subscription below is in order."
    )
  ).toBeInTheDocument();
  expect(screen.queryByText(GO_THROUGH)).not.toBeInTheDocument();
});

test("the package's limit and the daily limit each show in their own words", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ on: true, signedIn: true }));
  vi.mocked(relayAccount).mockResolvedValue({
    ...account,
    deviceLimit: 2,
    newDeviceLimitReached: true,
  });
  render(<RelaySection />);
  expect(
    await screen.findByText(
      "You've used all 2 devices in your package. Remove one to add another. Need more than 2 devices per person? Contact us."
    )
  ).toBeInTheDocument();
  expect(
    screen.getByText("You've added 30 devices today. Try again tomorrow.")
  ).toBeInTheDocument();
});

test("two devices of one name say when each last used the relay", async () => {
  // Seen on a real PC: two "DESKTOP-MC19178" rows (an old install on the
  // same PC), and nothing to tell which was which.
  vi.useFakeTimers({
    now: Date.parse("2026-12-06T15:00:00.000Z"),
    shouldAdvanceTime: true,
  });
  try {
    vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
    vi.mocked(relayAccount).mockResolvedValue({
      ...account,
      devices: [
        {
          deviceId: "d1",
          deviceKey: MINE,
          lastPassAt: "2026-12-06T14:55:00.000Z",
          name: "Studio",
          platform: "windows",
        },
        {
          deviceId: "d3",
          deviceKey: "cd".repeat(32),
          lastPassAt: "2026-12-04T15:00:00.000Z",
          name: "Studio",
          platform: "windows",
        },
      ],
    });
    render(<RelaySection />);
    expect(
      await screen.findByText("Studio (this computer), windows, used 5m ago.")
    ).toBeInTheDocument();
    expect(
      screen.getByText("Studio, windows, used 2 days ago.")
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Remove Studio, used 2 days ago" })
    ).toBeInTheDocument();
  } finally {
    vi.useRealTimers();
  }
});

test("removing a device asks first", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  vi.mocked(relayRemoveDevice).mockResolvedValue();
  render(<RelaySection />);
  fireEvent.click(await screen.findByRole("button", { name: "Remove Phone" }));
  expect(relayRemoveDevice).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Remove" }));
  await waitFor(() => expect(relayRemoveDevice).toHaveBeenCalledWith("d2"));
});

test("turning the relay on shows a refusal in the contract's words", async () => {
  vi.mocked(relayView).mockResolvedValue(view({ signedIn: true }));
  vi.mocked(relaySetEnabled).mockRejectedValue(
    "Our relay needs a subscription"
  );
  render(<RelaySection />);
  fireEvent.click(await screen.findByRole("switch", { name: "Our relay" }));
  expect(
    await screen.findByText("Our relay needs a subscription")
  ).toBeInTheDocument();
  expect(relaySetEnabled).toHaveBeenCalledWith(true);
});

test("a problem Rust reports is shown", async () => {
  vi.mocked(relayView).mockResolvedValue(
    view({
      on: true,
      problem: "This device was removed from your relay account",
      signedIn: true,
    })
  );
  render(<RelaySection />);
  expect(
    await screen.findByText("This device was removed from your relay account")
  ).toBeInTheDocument();
});

test("an old error doesn't hide what Rust reports now", async () => {
  vi.mocked(relayView).mockResolvedValue(
    view({
      on: true,
      problem: "Relay access is suspended for this account",
      signedIn: true,
    })
  );
  vi.mocked(relayAccount).mockRejectedValue("Can't reach our relay's service");
  render(<RelaySection />);
  expect(
    await screen.findByText("Can't reach our relay's service")
  ).toBeInTheDocument();
  expect(
    screen.getByText("Relay access is suspended for this account")
  ).toBeInTheDocument();
});
