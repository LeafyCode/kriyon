import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import {
  onRelaySignInAsk,
  type RelaySignInAsk,
  relayAnswerSignInAsk,
  relaySignInAskWaiting,
} from "../ipc/bridge.ts";
import { showToast } from "../ui/Toast.tsx";
import { SharedSignInHost } from "./SharedSignInHost.tsx";

vi.mock("../ipc/bridge.ts", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../ipc/bridge.ts")>()),
  onRelaySignInAsk: vi.fn(),
  relayAnswerSignInAsk: vi.fn(),
  relaySignInAskWaiting: vi.fn(),
}));
vi.mock("../ui/Toast.tsx", () => ({ showToast: vi.fn() }));

const ASK: RelaySignInAsk = {
  deviceName: "Jane's iPhone",
  userCode: "ABCD1234",
};

let asked: ((ask: RelaySignInAsk) => void) | null = null;

beforeEach(() => {
  vi.resetAllMocks();
  asked = null;
  vi.mocked(relaySignInAskWaiting).mockResolvedValue(null);
  vi.mocked(onRelaySignInAsk).mockImplementation((handler) => {
    asked = handler;
    return Promise.resolve(() => undefined);
  });
});

test("nothing shows until a device asks", async () => {
  render(<SharedSignInHost />);
  await waitFor(() => expect(relaySignInAskWaiting).toHaveBeenCalled());
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("a device's ask shows its name and code; yes signs it in", async () => {
  vi.mocked(relayAnswerSignInAsk).mockResolvedValue("Signed in");
  render(<SharedSignInHost />);
  await waitFor(() => expect(asked).not.toBeNull());
  asked?.(ASK);
  expect(
    await screen.findByText("Sign Jane's iPhone in to our relay?")
  ).toBeInTheDocument();
  expect(screen.getByText("ABCD1234")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
  await waitFor(() =>
    expect(relayAnswerSignInAsk).toHaveBeenCalledWith("ABCD1234", true)
  );
  await waitFor(() => expect(showToast).toHaveBeenCalledWith("Signed in"));
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("an ask made before the window opened is shown, and can be turned down", async () => {
  vi.mocked(relaySignInAskWaiting).mockResolvedValue(ASK);
  vi.mocked(relayAnswerSignInAsk).mockResolvedValue("Not signed in");
  render(<SharedSignInHost />);
  fireEvent.click(await screen.findByRole("button", { name: "Not now" }));
  await waitFor(() =>
    expect(relayAnswerSignInAsk).toHaveBeenCalledWith("ABCD1234", false)
  );
});

test("a newer ask can't be approved by a click meant for the one before", async () => {
  vi.mocked(relayAnswerSignInAsk).mockResolvedValue("Signed in");
  render(<SharedSignInHost />);
  await waitFor(() => expect(asked).not.toBeNull());
  asked?.(ASK);
  await screen.findByText("ABCD1234");
  // Another device asks while the person reaches for the button.
  asked?.({ deviceName: "A tablet", userCode: "WXYZ9876" });
  await screen.findByText("WXYZ9876");
  const signIn = screen.getByRole("button", { name: "Sign in" });
  expect(signIn).toBeDisabled();
  fireEvent.click(signIn);
  expect(relayAnswerSignInAsk).not.toHaveBeenCalled();
  // Once they have had time to read the new code, it answers that one.
  await waitFor(() => expect(signIn).toBeEnabled());
  fireEvent.click(signIn);
  await waitFor(() =>
    expect(relayAnswerSignInAsk).toHaveBeenCalledWith("WXYZ9876", true)
  );
});
