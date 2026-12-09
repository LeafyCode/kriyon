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
    // When it was asked too: two prompts that read alike are two questions.
    key: `-1:${session?.questionAskedAt ?? ""}:${question}`,
    unread: {
      header: "",
      kind: "asking",
      options: session?.question?.options ?? [],
      question,
      seq: -1,
    },
  };
}

/** How an answer went, held to the question (its key) the line is about. */
export interface AnswerLine extends Answered {
  about: string | null;
}

/**
 * The line for how an answer went, held to its question: the one showing
 * when it was tapped (`tapped`, its key), or, for an answer not sent
 * because the question changed, the one showing instead (`instead`).
 */
export function answerLine(
  how: Answered,
  tapped: string | null,
  instead: string | null
): AnswerLine {
  return { ...how, about: how.changedTo === undefined ? tapped : instead };
}

/**
 * `line`, while it belongs under the question showing (`showing`, its
 * key): how an answer went shows until another question does.
 */
export function lineUnder(
  line: AnswerLine | null,
  showing: string | null
): AnswerLine | null {
  return line && (!showing || line.about === showing) ? line : null;
}

/**
 * The key of the question a session shows on Home now, where nothing is
 * read: from the computer's summary alone, as the store has it.
 */
export function homeQuestionKey(
  hostId: string,
  sessionId: string
): string | null {
  const session = usePhone
    .getState()
    .states[hostId]?.sessions.find((one) => one.id === sessionId);
  return questionShowing(undefined, session).key;
}

/** The question a session shows now, as the store has it. */
function showingNow(
  hostId: string,
  sessionId: string
): {
  /** When the computer says it was asked, when it says. */
  askedAt: string | null;
  key: string | null;
  question: SessionQuestion | null;
  /** The entry it was read from, when it was read. */
  seq: number | null;
} {
  const { readable, states } = usePhone.getState();
  const session = states[hostId]?.sessions.find((one) => one.id === sessionId);
  const { key, read, unread } = questionShowing(
    readable[readableKey(hostId, sessionId)]?.entries,
    session
  );
  const showing = read ?? unread;
  return {
    askedAt: session?.questionAskedAt ?? null,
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
 * Which question the person saw, beyond its words: the entry it was read
 * from (the readable view), and when the computer says it was asked (Home,
 * where nothing is read).
 */
export interface SeenAs {
  askedAt?: string | null;
  seq?: number | null;
}

/** Whether both are known and not the same. */
function differ<T>(one: T | null | undefined, other: T | null): boolean {
  return one !== null && one !== undefined && other !== null && one !== other;
}

/**
 * Answer `tapped`, the question the person saw, with `answer`: show the
 * session's screen, send the key once the screen has come and the question
 * is still that one, hear the computer's word on it, then give the screen
 * up again.
 *
 * `seen` tells two prompts that read alike apart. With neither of its
 * parts known (a computer whose Kriyon doesn't say when a question was
 * asked), only the words and choices can.
 */
export function answerSeen(
  hostId: string,
  sessionId: string,
  answer: AnswerKey,
  tapped: SessionQuestion,
  seen: SeenAs = {}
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
      // Another entry asks now, or one asked at another time: another
      // question, whatever its words.
      const another =
        differ(seen.seq, now.seq) || differ(seen.askedAt, now.askedAt);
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
