import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import {
  onRemoteCodeWanted,
  type RemoteStatus,
  remoteEnterCode,
  remoteStatus,
  remoteStopPairing,
} from "../ipc/bridge.ts";
import { useRemote } from "../state/remote.ts";
import { AccountPairHost } from "./AccountPairHost.tsx";

vi.mock("../ipc/bridge.ts", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../ipc/bridge.ts")>()),
  onRemoteCodeWanted: vi.fn(),
  remoteDevices: vi.fn(() => Promise.resolve([])),
  remoteEnterCode: vi.fn(),
  remoteStatus: vi.fn(),
  remoteStopPairing: vi.fn(() => Promise.resolve()),
}));

const idle: RemoteStatus = {
  enabled: true,
  firewallAsks: false,
  hostId: "ab".repeat(32),
  pairing: { state: "idle" },
  port: 49_731,
  routes: null,
};

const asking = (byAccount: boolean): RemoteStatus => ({
  ...idle,
  pairing: {
    byAccount,
    deviceName: "Jane's iPhone",
    expiresAtMs: Date.now() + 200_000,
    role: "controller",
    state: "codeWanted",
  },
});

const TYPES_IN_SESSIONS = /type in your sessions/;

let wanted: (() => void) | null = null;

beforeEach(() => {
  vi.resetAllMocks();
  useRemote.setState(useRemote.getInitialState());
  wanted = null;
  vi.mocked(remoteStatus).mockResolvedValue(idle);
  vi.mocked(onRemoteCodeWanted).mockImplementation((handler) => {
    wanted = () => handler({ deviceName: "Jane's iPhone" });
    return Promise.resolve(() => undefined);
  });
});

test("a device asking through the relay account is asked about wherever the person is", async () => {
  render(<AccountPairHost />);
  await waitFor(() => expect(wanted).not.toBeNull());
  expect(screen.queryByRole("dialog")).toBeNull();
  vi.mocked(remoteStatus).mockResolvedValue(asking(true));
  wanted?.();
  expect(
    await screen.findByText("Jane's iPhone asks to pair with this computer")
  ).toBeInTheDocument();
  expect(screen.getByText(TYPES_IN_SESSIONS)).toBeInTheDocument();
  vi.mocked(remoteEnterCode).mockResolvedValue({
    deviceId: "cd".repeat(32),
    name: "Jane's iPhone",
    outcome: "paired",
    role: "controller",
  });
  fireEvent.change(screen.getByRole("textbox", { name: "Pairing code" }), {
    target: { value: "123456" },
  });
  vi.mocked(remoteStatus).mockResolvedValue(idle);
  fireEvent.submit(screen.getByRole("textbox", { name: "Pairing code" }));
  await waitFor(() => expect(remoteEnterCode).toHaveBeenCalledWith("123456"));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

test("a QR pairing's code is asked in Settings, not here", async () => {
  vi.mocked(remoteStatus).mockResolvedValue(asking(false));
  render(<AccountPairHost />);
  await waitFor(() => expect(remoteStatus).toHaveBeenCalled());
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("not mine: the ask is turned down", async () => {
  vi.mocked(remoteStatus).mockResolvedValue(asking(true));
  render(<AccountPairHost />);
  fireEvent.click(await screen.findByRole("button", { name: "Not mine" }));
  await waitFor(() => expect(remoteStopPairing).toHaveBeenCalled());
});
