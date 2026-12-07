/**
 * Claude's question answered from the phone: a button for each choice,
 * which sends that choice's number key, and Esc, as the desktop offers them
 * (answerKeys, ADR-0063). Free typing stays off while Claude asks.
 *
 * The terminal view's screen is on, so its answers go at once and their
 * refusals show there. Elsewhere (the readable view) the screen comes on
 * for the answer (state/answer.ts).
 */
import { useState } from "react";
import { Pressable, Text, View } from "react-native";
import type { SessionQuestion } from "../../../../src/remote/hostSummary.ts";
import {
  type AnswerKey,
  answerKeys,
} from "../../../../src/remote/remoteScreen.ts";
import { KriyonNative } from "../../modules/kriyon-native/index.ts";
import { Button, useLook } from "../kit.tsx";
import { type Answered, answerSeen } from "../state/answer.ts";
import { wordsOf } from "../state/words.ts";
import { fonts, type Tokens } from "../theme.ts";

const utf8 = new TextEncoder();

/** A choice's "1. " in front of its words. */
const NUMBERED = /^\d+\.\s*/;

/** A choice row's fill: Esc is clear; a pressed choice deepens. */
function rowFill(t: Tokens, esc: boolean, pressed: boolean): string {
  if (esc) {
    return "transparent";
  }
  return pressed ? t.amberChip : t.amberWell;
}

/** One choice as a full-width row: its number, then its words. */
function ChoiceRow({
  answer,
  disabled,
  onPress,
}: {
  answer: AnswerKey;
  disabled: boolean;
  onPress: () => void;
}) {
  const { t, text } = useLook();
  const esc = answer.key === "\u001b";
  const number = esc ? null : answer.key;
  const words = esc ? answer.label : answer.label.replace(NUMBERED, "");
  return (
    <Pressable
      accessibilityLabel={answer.label}
      accessibilityRole="button"
      accessibilityState={{ disabled }}
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => ({
        alignItems: "center",
        backgroundColor: rowFill(t, esc, pressed),
        borderColor: esc ? t.lineStrong : t.amberWellLine,
        borderRadius: 14,
        borderWidth: 1,
        flexDirection: "row",
        gap: 12,
        justifyContent: esc ? "center" : "flex-start",
        minHeight: 48,
        opacity: disabled ? 0.5 : 1,
        paddingHorizontal: 14,
        paddingVertical: 10,
      })}
    >
      {number ? (
        <Text
          style={{
            color: t.amberInk,
            fontFamily: fonts.monoMedium,
            fontSize: 14,
          }}
        >
          {number}
        </Text>
      ) : null}
      <Text
        style={[
          text.body,
          esc
            ? { color: t.ink2, fontFamily: fonts.medium }
            : { color: t.ink1, flex: 1 },
        ]}
      >
        {words}
      </Text>
    </Pressable>
  );
}

/**
 * Where the question is seen. On the terminal view the session's screen
 * shows already; its choices may not be known (a permission prompt), which
 * offers arrows and Enter. Elsewhere the screen comes on for the answer,
 * which is held to the question the person tapped.
 */
type Seen =
  | { question: SessionQuestion | null | undefined; screenOn: true }
  | {
      /** When the computer says the question was asked, when it says. */
      askedAt?: string | null;
      question: SessionQuestion;
      screenOn: false;
      /** The entry the question was read from, when it was read. */
      seq?: number;
    };

export function Answers({
  hostId,
  onAnswered,
  sessionId,
  stacked = false,
  ...seen
}: Seen & {
  hostId: string;
  /** What came of an answer, to show: a refusal, or how it went. */
  onAnswered: (answered: Answered) => void;
  sessionId: string;
  /** One full-width button per line (the question sheet), not a row. */
  stacked?: boolean;
}) {
  const [answering, setAnswering] = useState(false);
  const pick = (answer: AnswerKey) => {
    if (seen.screenOn) {
      KriyonNative.input(hostId, sessionId, utf8.encode(answer.key)).catch(
        (error: unknown) => onAnswered({ line: wordsOf(error), ok: false })
      );
      return;
    }
    // One answer at a time while the screen comes for it.
    setAnswering(true);
    answerSeen(hostId, sessionId, answer, seen.question, {
      askedAt: seen.askedAt,
      seq: seen.seq,
    })
      .then(onAnswered)
      .finally(() => setAnswering(false));
  };
  return (
    <View
      accessibilityLabel="Answers"
      style={
        stacked
          ? { gap: 8 }
          : { flexDirection: "row", flexWrap: "wrap", gap: 8 }
      }
    >
      {answerKeys(seen.question).map((answer) =>
        stacked ? (
          <ChoiceRow
            answer={answer}
            disabled={answering}
            key={answer.label}
            onPress={() => pick(answer)}
          />
        ) : (
          <Button
            disabled={answering}
            key={answer.label}
            kind={answer.key === "\u001b" ? "ghost" : "amber"}
            label={answer.label}
            onPress={() => pick(answer)}
          />
        )
      )}
    </View>
  );
}
