import { beforeEach, expect, jest, test } from "@jest/globals";
import { Linking } from "react-native";
import {
  KriyonNative,
  type PhoneRelay,
} from "../../modules/kriyon-native/index.ts";
import { openHttps, useRelay } from "./relay.ts";

jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: {
    relay: jest.fn(),
    relayAccount: jest.fn(),
    relaySignIn: jest.fn(),
    relayWaitSignIn: jest.fn(),
  },
}));

const native = jest.mocked(KriyonNative);
const NO_PAGE =
  "The sign-in page couldn't be opened. Cancel, then sign in again.";

const signedOut: PhoneRelay = {
  available: true,
  on: false,
  passExpiresAt: null,
  problem: null,
  signedIn: false,
  signIn: null,
};

/** A sign-in in progress whose page is `page`. */
const signInAt = (page: string) => ({
  userCode: "ABCD1234",
  verificationUri: page,
  verificationUriComplete: page,
});

let opened = jest.spyOn(Linking, "openURL");

beforeEach(() => {
  jest.clearAllMocks();
  opened = jest.spyOn(Linking, "openURL").mockResolvedValue(true as never);
  useRelay.setState(useRelay.getInitialState());
});

test("only an https page is handed to the phone to open", async () => {
  expect(await openHttps("https://x")).toBe(true);
  expect(opened).toHaveBeenCalledWith("https://x");
  opened.mockClear();
  const refused = [
    "http://bisbig.test/device",
    "intent://bisbig.test/device#Intent;scheme=https;end",
    "javascript:alert(1)",
    "file:///etc/hosts",
    " https://x",
    "https://x y",
    "https:x",
    // What comes before `@` is a user name: the page is what follows.
    "https://bisbig.test@elsewhere.test/device",
    "https://bisbig.test:443@elsewhere.test",
    "https://bisbig.test\\@elsewhere.test",
    "https:///device",
    "not an address",
    "",
  ];
  expect(await Promise.all(refused.map(openHttps))).toEqual(
    refused.map(() => false)
  );
  expect(opened).not.toHaveBeenCalled();
});

test("a page the phone couldn't open is said, not thrown", async () => {
  opened.mockRejectedValue(new Error("no browser"));
  expect(await openHttps("https://x")).toBe(false);
});

test("a sign-in whose page isn't https opens nothing, and says the page couldn't be opened", async () => {
  useRelay.setState({ view: signedOut });
  native.relaySignIn.mockResolvedValue(signInAt("intent://evil.test/device"));
  native.relayWaitSignIn.mockReturnValue(new Promise(() => undefined));
  useRelay.getState().signIn();
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  expect(opened).not.toHaveBeenCalled();
  expect(useRelay.getState().error).toBe(NO_PAGE);
  // The code still shows, with its Cancel.
  expect(useRelay.getState().view?.signIn?.userCode).toBe("ABCD1234");
});

test("opening the sign-in page again goes through the same check", async () => {
  useRelay.setState({
    view: { ...signedOut, signIn: signInAt("http://bisbig.test/device") },
  });
  await useRelay.getState().openSignInPage();
  expect(opened).not.toHaveBeenCalled();
  expect(useRelay.getState().error).toBe(NO_PAGE);
  useRelay.setState({
    error: null,
    view: { ...signedOut, signIn: signInAt("https://bisbig.test/device") },
  });
  await useRelay.getState().openSignInPage();
  expect(opened).toHaveBeenCalledWith("https://bisbig.test/device");
  expect(useRelay.getState().error).toBeNull();
});
