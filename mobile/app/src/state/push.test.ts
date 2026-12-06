import { beforeEach, expect, jest, test } from "@jest/globals";
import {
  addPushTokenListener,
  getDevicePushTokenAsync,
  requestPermissionsAsync,
} from "expo-notifications";
import { KriyonNative } from "../../modules/kriyon-native/index.ts";
import { alertsCanWork, alertsWord, pushLine, registerPush } from "./push.ts";

jest.mock("expo-notifications", () => ({
  addPushTokenListener: jest.fn(() => ({ remove: jest.fn() })),
  getDevicePushTokenAsync: jest.fn(),
  requestPermissionsAsync: jest.fn(),
}));

jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: { hasPushService: jest.fn(), setPushToken: jest.fn() },
}));

const native = jest.mocked(KriyonNative);
const permissions = jest.mocked(requestPermissionsAsync);
const token = jest.mocked(getDevicePushTokenAsync);
const rotated = jest.mocked(addPushTokenListener);

beforeEach(() => {
  jest.clearAllMocks();
  native.hasPushService.mockReturnValue(true);
});

test("with alerts allowed, the raw push token goes to Rust", async () => {
  permissions.mockResolvedValue({ granted: true } as never);
  token.mockResolvedValue({ data: "a1b2", type: "ios" });
  native.setPushToken.mockResolvedValue(true);
  expect(await registerPush()).toBe("on");
  expect(native.setPushToken).toHaveBeenCalledWith("a1b2", "apns");
});

test("an Android token is an FCM one", async () => {
  permissions.mockResolvedValue({ granted: true } as never);
  token.mockResolvedValue({ data: "fcm-token", type: "android" });
  native.setPushToken.mockResolvedValue(true);
  await registerPush();
  expect(native.setPushToken).toHaveBeenCalledWith("fcm-token", "fcm");
});

test("alerts not allowed: nothing is asked of the push service", async () => {
  permissions.mockResolvedValue({ granted: false } as never);
  expect(await registerPush()).toBe("not allowed");
  expect(token).not.toHaveBeenCalled();
  expect(native.setPushToken).not.toHaveBeenCalled();
});

test("a build without a push sender says push is off", async () => {
  permissions.mockResolvedValue({ granted: true } as never);
  token.mockResolvedValue({ data: "a1b2", type: "ios" });
  native.setPushToken.mockResolvedValue(false);
  expect(await registerPush()).toBe("off");
});

test("no push token (the Simulator has none) is said, not thrown", async () => {
  permissions.mockResolvedValue({ granted: true } as never);
  token.mockRejectedValue(new Error("no valid aps-environment entitlement"));
  expect(await registerPush()).toBe(
    "unavailable: no valid aps-environment entitlement"
  );
});

test("a permission call that fails says so, never thrown", async () => {
  permissions.mockRejectedValue(new Error("notifications module missing"));
  expect(await registerPush()).toBe(
    "unavailable: notifications module missing"
  );
});

test("a token of another kind (a web one) is not taken for an iPhone's", async () => {
  permissions.mockResolvedValue({ granted: true } as never);
  token.mockResolvedValue({ data: {}, type: "web" } as never);
  expect(await registerPush()).toBe("unavailable: no phone push service here");
  expect(native.setPushToken).not.toHaveBeenCalled();
});

test("a token the push service renews goes to Rust again", async () => {
  permissions.mockResolvedValue({ granted: true } as never);
  token.mockResolvedValue({ data: "a1b2", type: "ios" });
  native.setPushToken.mockResolvedValue(true);
  await registerPush();
  const [listener] = rotated.mock.calls[0] as unknown as [
    (next: { data: string; type: string }) => void,
  ];
  listener({ data: "c3d4", type: "ios" });
  expect(native.setPushToken).toHaveBeenLastCalledWith("c3d4", "apns");
});

test("a renewed token that didn't reach Rust says alerts can't arrive, not that they are on", async () => {
  permissions.mockResolvedValue({ granted: true } as never);
  token.mockResolvedValue({ data: "a1b2", type: "ios" });
  native.setPushToken.mockResolvedValue(true);
  const renewed = jest.fn();
  expect(await registerPush(renewed)).toBe("on");
  const [listener] = rotated.mock.calls[0] as unknown as [
    (next: { data: string; type: string }) => void,
  ];
  native.setPushToken.mockRejectedValueOnce(new Error("store is locked"));
  listener({ data: "c3d4", type: "ios" });
  await Promise.resolve();
  await Promise.resolve();
  expect(renewed).toHaveBeenLastCalledWith("unavailable: store is locked");
  // The next renewal that arrives says they are on again.
  listener({ data: "e5f6", type: "ios" });
  await Promise.resolve();
  await Promise.resolve();
  expect(renewed).toHaveBeenLastCalledWith("on");
});

test("an Android build without a Firebase file says so, and asks nothing", async () => {
  native.hasPushService.mockReturnValue(false);
  expect(await registerPush()).toBe("needs Firebase");
  expect(permissions).not.toHaveBeenCalled();
  expect(token).not.toHaveBeenCalled();
});

test("the alerts line says what it means and what to do, in plain words", () => {
  expect(pushLine("needs Firebase")).toBe(
    "This build of Kriyon can't get alerts. The App Store and Google Play builds can."
  );
  expect(pushLine("not allowed")).toBe(
    "The phone doesn't let Kriyon show alerts. Allow them in the phone's settings."
  );
  expect(pushLine("unavailable: no aps-environment")).toBe(
    "Alerts can't reach this phone right now."
  );
  expect(pushLine("off")).toBe("Alerts are off on this phone.");
  expect(pushLine("on")).toBe("");
});

test("the alerts switch shows only where alerts can work", () => {
  expect(alertsCanWork("on")).toBe(true);
  expect(alertsCanWork("off")).toBe(true);
  expect(alertsCanWork("not allowed")).toBe(true);
  expect(alertsCanWork(null)).toBe(true);
  expect(alertsCanWork("needs Firebase")).toBe(false);
  expect(alertsCanWork("unavailable: no aps-environment")).toBe(false);
});

test("alerts say where they stand in a word", () => {
  expect(alertsWord("on")).toEqual({ label: "On", tone: "green" });
  expect(alertsWord("off")).toEqual({ label: "Off", tone: "plain" });
  expect(alertsWord("not allowed")).toEqual({
    label: "Not allowed",
    tone: "amber",
  });
  expect(alertsWord("needs Firebase")).toEqual({
    label: "Not in this build",
    tone: "plain",
  });
  expect(alertsWord("unavailable: no aps-environment")).toEqual({
    label: "Unavailable",
    tone: "amber",
  });
  expect(alertsWord(null)).toEqual({ label: "Checking…", tone: "plain" });
});
