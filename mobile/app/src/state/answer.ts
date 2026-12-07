/**
 * Answering Claude's question where the session's screen is off (the
 * readable view, Home). The computer takes an answer only from a phone whose
 * screen showed the question (a device can't answer what it never saw), so
 * the screen comes on for the answer: the key waits for the screen, the
 * computer's word on it is heard, and the screen is given up again.
 *
 * The key is a choice's number, which means something only for the
 * question it was tapped on. So it is sent only while that question still
 * shows: if another took its place meanwhile, nothing is sent.
 */
import {
  mayAnswer,
  type SessionQuestion,
  type SessionSummary,
} from "../../../../src/remote/hostSummary.ts";
import type { ShownEntry } from "../../../../src/remote/readableSummary.ts";
import {
  type AnswerKey,
  askLine,
  decodeScreenFrame,
  receiptLine,
} from "../../../../src/remote/remoteScreen.ts";
import { KriyonNative } from "../../modules/kriyon-native/index.ts";
import { readableKey, usePhone } from "./phone.ts";
import { wordsOf } from "./words.ts";

const utf8 = new TextEncoder();

/** How long an answer waits for the screen and the computer's word. */
const ANSWER_WAIT_MS = 15_000;

/** What came of an answer: its line to show, and whether it went. */
export interface Answered {
  /**
   * Not sent, because the question changed: the key (`questionShowing`'s)
   * of the one showing instead, `null` when none does. The line is about
   * that one, not the one tapped.
   */
  changedTo?: string | null;
  line: string;
  ok: boolean;
}

/**
 * The question showing now, on a phone that may answer it: the last entry
 * read when it is Claude's question (`read`), else one with nothing to read
 * (a folder-trust or permission prompt), made from what the computer says
 * of it (`unread`). `key` tells one question from the next.
 */
export function questionShowing(
  entries: ShownEntry[] | undefined,
  session: SessionSummary | undefined
): { key: string | null; read?: ShownEntry; unread?: ShownEntry } {
  if (!mayAnswer(session)) {
    return { key: null };
  }
  const last = entries?.at(-1);
  if (last?.kind === "asking") {
    return { key: `${last.seq}:${last.question}`, read: last };
  }
  const question = askLine(session?.question?.text);
  return {
    key: `-1:${question}`,
    unread: {
      header: "",
      kind: "asking",
      options: session?.question?.options ?? [],
      question,
      seq: -1,
    },
  };
}

/** The question a session shows now, as the store has it. */
function showingNow(
  hostId: string,
  sessionId: string
): {
  key: string | null;
  question: SessionQuestion | null;
  /** The entry it was read from, when it was read. */
  seq: number | null;
} {
  const { readable, states } = usePhone.getState();
  const { key, read, unread } = questionShowing(
    readable[readableKey(hostId, sessionId)]?.entries,
    states[hostId]?.sessions.find((one) => one.id === sessionId)
  );
  const showing = read ?? unread;
  return {
    key,
    question:
      showing?.kind === "asking"
        ? { options: showing.options, text: showing.question }
        : null,
    seq: read ? read.seq : null,
  };
}

/**
 * Whether both ask the same thing: the same words, the same choices. A
 * question with no words reads the same from either side (`askLine`).
 */
function sameQuestion(
  one: SessionQuestion,
  other: SessionQuestion | null
): boolean {
  return (
    other !== null &&
    askLine(one.text) === askLine(other.text) &&
    one.options.length === other.options.length &&
    one.options.every((option, at) => option === other.options[at])
  );
}

/**
 * Answer `tapped`, the question the person saw, with `answer`: show the
 * session's screen, send the key once the screen has come and the question
 * is still that one, hear the computer's word on it, then give the screen
 * up again.
 *
 * `tappedSeq` is the entry the question was read from, when it was read
 * (the readable view): two prompts that read alike are then told apart by
 * it. From Home, where nothing is read, only the words and choices can
 * tell them apart.
 */
export function answerSeen(
  hostId: string,
  sessionId: string,
  answer: AnswerKey,
  tapped: SessionQuestion,
  tappedSeq: number | null = null
): Promise<Answered> {
  const { hideScreen, showScreen } = usePhone.getState();
  return new Promise((resolve) => {
    let sent = false;
    let done = false;
    const finish = (answered: Answered) => {
      if (done) {
        return;
      }
      done = true;
      clearTimeout(timer);
      frames.remove();
      hideScreen(hostId, sessionId, "answer").catch(() => undefined);
      resolve(answered);
    };
    /** The screen came: send the key, if the question is still the one. */
    const send = () => {
      const now = showingNow(hostId, sessionId);
      // Another entry asks now: another question, whatever its words.
      const another =
        tappedSeq !== null && now.seq !== null && tappedSeq !== now.seq;
      if (another || !sameQuestion(tapped, now.question)) {
        finish({
          changedTo: now.key,
          line: "The question changed, so your answer wasn't sent.",
          ok: false,
        });
        return;
      }
      sent = true;
      KriyonNative.input(hostId, sessionId, utf8.encode(answer.key)).catch(
        (error: unknown) => finish({ line: wordsOf(error), ok: false })
      );
    };
    const frames = KriyonNative.addListener("onScreenFrame", (event) => {
      if (event.hostId !== hostId || event.sessionId !== sessionId) {
        return;
      }
      const frame = decodeScreenFrame(event.frame);
      if (frame?.kind === "screen" && !sent) {
        send();
      } else if (frame?.kind === "receipt" && sent) {
        finish(
          frame.written
            ? { line: "Answered.", ok: true }
            : { line: receiptLine(false), ok: false }
        );
      } else if (frame?.kind === "refused") {
        finish({
          line: frame.words || "The other computer refused that.",
          ok: false,
        });
      }
    });
    const timer = setTimeout(
      () =>
        finish({ line: "The computer didn't answer. Try again.", ok: false }),
      ANSWER_WAIT_MS
    );
    showScreen(hostId, sessionId, "answer").catch((error: unknown) =>
      finish({ line: wordsOf(error), ok: false })
    );
  });
}
