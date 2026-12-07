import { beforeEach, expect, jest, test } from "@jest/globals";
import type {
  HostSummary,
  SessionQuestion,
} from "../../../../src/remote/hostSummary.ts";
import {
  KriyonNative,
  type ScreenFrameEvent,
} from "../../modules/kriyon-native/index.ts";
import { answerSeen } from "./answer.ts";
import { readableKey, usePhone } from "./phone.ts";

const frameListeners: ((event: ScreenFrameEvent) => void)[] = [];

jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: {
    addListener: jest.fn((_name: string, listener: never) => {
      frameListeners.push(listener);
      return { remove: jest.fn() };
    }),
    input: jest.fn(() => Promise.resolve()),
    setView: jest.fn(() => Promise.resolve()),
  },
}));

jest.mock("./push.ts", () => ({ registerPush: jest.fn() }));

const native = jest.mocked(KriyonNative);
const MAC = "ab".repeat(32);
/** A whole screen, 80 × 24, and the computer's word that a key arrived. */
const SCREEN = [1, 0, 80, 0, 24, 0];
const WRITTEN = [2, 1];
const YES = { key: "1", label: "1. Yes" };

/** The computer's screen stream sends `frame` for the session. */
function screenFrame(frame: number[]) {
  for (const listener of frameListeners) {
    listener({ frame: new Uint8Array(frame), hostId: MAC, sessionId: "s1" });
  }
}

/** A computer whose session s1 asks `question` of this Controller. */
function asking(question: SessionQuestion | null): HostSummary {
  return {
    hostId: MAC,
    hostName: "Mac",
    link: "connected",
    mayStart: false,
    projects: [],
    refused: null,
    role: "controller",
    sessions: [
      {
        dialogOpen: question !== null,
        id: "s1",
        lastChangeMs: 0,
        mayType: true,
        needsYou: question !== null,
        projectId: "p",
        question,
        standing: "awaiting_input",
        status: "waiting",
        title: "Fix the login",
        typing: "host",
      },
    ],
  };
}

/** The views asked of Rust, in order, as [open, screen]. */
function viewsAsked(): [boolean, string][] {
  return native.setView.mock.calls.map(
    ([, , , open, screen]) => [open, screen] as [boolean, string]
  );
}

beforeEach(() => {
  jest.clearAllMocks();
  frameListeners.length = 0;
  usePhone.setState(usePhone.getInitialState());
});

test("an answer from Home opens the session to see the question, sends its key, then closes it", async () => {
  const question = { options: ["Yes", "No"], text: "Run npm install zod?" };
  usePhone.setState({ states: { [MAC]: asking(question) } });
  const answered = answerSeen(MAC, "s1", YES, question);
  expect(viewsAsked()).toEqual([[true, "fresh"]]);
  expect(native.input).not.toHaveBeenCalled();
  screenFrame(SCREEN);
  expect(native.input).toHaveBeenCalledWith(
    MAC,
    "s1",
    new TextEncoder().encode("1")
  );
  screenFrame(WRITTEN);
  expect(await answered).toEqual({ line: "Answered.", ok: true });
  // Nothing else shows the session: it doesn't stay open behind Home.
  expect(viewsAsked().at(-1)).toEqual([false, "off"]);
});

test("the key is held back when another question with the same words took its place", async () => {
  // Two permission prompts that read alike: the entry read tells them apart.
  const tapped = { options: ["Yes", "No"], text: "Run the tests?" };
  const entry = (seq: number) => ({
    header: "",
    kind: "asking" as const,
    options: tapped.options,
    question: tapped.text,
    seq,
  });
  const read = (seq: number) => ({
    readable: {
      [readableKey(MAC, "s1")]: {
        entries: [entry(seq)],
        moreOlder: false,
        older: [],
        unavailable: null,
      },
    },
  });
  usePhone.setState({ states: { [MAC]: asking(tapped) }, ...read(5) });
  const answered = answerSeen(MAC, "s1", YES, tapped, { seq: 5 });
  // Answered at the computer; the next prompt asks the same.
  usePhone.setState(read(9));
  screenFrame(SCREEN);
  expect(await answered).toEqual({
    changedTo: "9:Run the tests?",
    line: "The question changed, so your answer wasn't sent.",
    ok: false,
  });
  expect(native.input).not.toHaveBeenCalled();
});

test("an answer tapped on Home is held back when a later question with the same words took its place", async () => {
  // Nothing is read on Home: when each was asked tells the two apart.
  const tapped = { options: ["Yes", "No"], text: "Allow Bash?" };
  const askedAt = (at: string): { states: Record<string, HostSummary> } => {
    const summary = asking(tapped);
    return {
      states: {
        [MAC]: {
          ...summary,
          sessions: summary.sessions.map((one) => ({
            ...one,
            questionAskedAt: at,
          })),
        },
      },
    };
  };
  usePhone.setState(askedAt("2026-07-02T10:00:00Z"));
  const answered = answerSeen(MAC, "s1", YES, tapped, {
    askedAt: "2026-07-02T10:00:00Z",
  });
  // Answered at the computer; the next prompt asks the same.
  usePhone.setState(askedAt("2026-07-02T10:00:09Z"));
  screenFrame(SCREEN);
  expect(await answered).toEqual({
    changedTo: "-1:2026-07-02T10:00:09Z:Allow Bash?",
    line: "The question changed, so your answer wasn't sent.",
    ok: false,
  });
  expect(native.input).not.toHaveBeenCalled();
});

test("a computer that doesn't say when a question was asked still gets the answer", async () => {
  // An older Kriyon on the computer: only the words can tell.
  const question = { options: ["Yes", "No"], text: "Allow Bash?" };
  usePhone.setState({ states: { [MAC]: asking(question) } });
  const answered = answerSeen(MAC, "s1", YES, question, { askedAt: null });
  screenFrame(SCREEN);
  screenFrame(WRITTEN);
  expect(await answered).toEqual({ line: "Answered.", ok: true });
});

test("a question with no words is still the same question", async () => {
  const question = { options: ["Yes", "No"], text: "" };
  usePhone.setState({ states: { [MAC]: asking(question) } });
  const answered = answerSeen(MAC, "s1", YES, question);
  screenFrame(SCREEN);
  expect(native.input).toHaveBeenCalledTimes(1);
  screenFrame(WRITTEN);
  await answered;
});

test("the key is held back when the choices changed, even under the same words", async () => {
  const tapped = { options: ["Yes", "No"], text: "Go on?" };
  usePhone.setState({ states: { [MAC]: asking(tapped) } });
  const answered = answerSeen(MAC, "s1", YES, tapped);
  usePhone
    .getState()
    .hostChanged(asking({ options: ["No", "Yes"], text: "Go on?" }));
  screenFrame(SCREEN);
  expect(await answered).toEqual({
    changedTo: "-1::Go on?",
    line: "The question changed, so your answer wasn't sent.",
    ok: false,
  });
  expect(native.input).not.toHaveBeenCalled();
  // A late word from the computer changes nothing.
  screenFrame(WRITTEN);
  expect(native.input).not.toHaveBeenCalled();
});
