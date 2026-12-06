/**
 * A session's readable view: what the desktop's Structured view shows, at
 * phone width, in the mobile design's look, from the entries Rust reads off
 * the computer. A Controller answers the question showing now by its
 * choices, each a button that sends its number key (ADR-0063); a Viewer
 * reads the options only. On a Controller, a message typed below goes to
 * Claude, as typed into the terminal. It never touches the terminal's size.
 */
import { type ComponentRef, useRef, useState } from "react";
import {
  ScrollView,
  type StyleProp,
  Text,
  TextInput,
  type TextStyle,
  View,
} from "react-native";
import type { SessionSummary } from "../../../../src/remote/hostSummary.ts";
import type {
  ReadableSummary,
  ShownEntry,
  ShownKind,
} from "../../../../src/remote/readableSummary.ts";
import { askLine } from "../../../../src/remote/remoteScreen.ts";
import {
  Button,
  Icon,
  IconButton,
  useLook,
  useReduceMotion,
  Waiting,
} from "../kit.tsx";
import { marksOf } from "../state/marks.ts";
import { readableKey, usePhone } from "../state/phone.ts";
import { wordsOf } from "../state/words.ts";
import { fonts, type Tokens } from "../theme.ts";
import { type Answered, Answers } from "./Answers.tsx";

/** How near the bottom still counts as following the newest entry. */
const FOLLOW_SLACK = 48;
/** How near the top asks for the older entries before. */
const OLDER_SLACK = 400;

type StepState = Extract<ShownKind, { kind: "step" }>["state"];

/** A step's mark, its colour and the word a screen reader says for it. */
function stepLook(
  t: Tokens
): Record<StepState, { color: string; mark: string; word: string }> {
  return {
    done: { color: t.green, mark: "✓", word: "Done" },
    failed: { color: t.red, mark: "✕", word: "Failed" },
    running: { color: t.accentBright, mark: "●", word: "Running" },
  };
}

/** A report's outcome colour: finished and failed as the desktop's. */
function outcomeColor(t: Tokens, outcome: string): string {
  if (outcome === "Finished") {
    return t.greenInk;
  }
  return outcome === "Failed" ? t.red : t.ink2;
}

/** Where an answer to the question showing goes, and where its refusal is
 *  told; `null` when this phone can't answer it. */
interface Answering {
  hostId: string;
  onAnswered: (answered: Answered) => void;
  sessionId: string;
  /** Show the terminal: a question whose choices aren't known is answered
   *  there, by arrows, with the highlighted line in view. */
  toTerminal: () => void;
}

/** Claude's words with their bold and code shown, not their marks. */
function Marked({ text }: { text: string }) {
  const { t } = useLook();
  return marksOf(text).map((mark, index) => {
    if (mark.bold) {
      return (
        <Text
          // biome-ignore lint/suspicious/noArrayIndexKey: runs never move
          key={index}
          style={{ color: t.ink, fontFamily: fonts.bold }}
        >
          {mark.text}
        </Text>
      );
    }
    if (mark.code) {
      return (
        <Text
          // biome-ignore lint/suspicious/noArrayIndexKey: runs never move
          key={index}
          style={{
            backgroundColor: t.overlay,
            color: t.ink2,
            fontFamily: fonts.mono,
            fontSize: 13,
          }}
        >
          {` ${mark.text} `}
        </Text>
      );
    }
    return mark.text;
  });
}

function Entry({
  entry,
  id = `entry-${entry.seq}`,
}: {
  entry: ShownEntry;
  /** Its test id: an older entry's numbers are its own. */
  id?: string;
}) {
  const { t, text } = useLook();
  switch (entry.kind) {
    case "you":
      return (
        <View
          accessibilityLabel={`You said: ${entry.text}`}
          accessible
          style={{
            alignSelf: "flex-end",
            backgroundColor: t.accentSoft,
            borderBottomRightRadius: 4,
            borderColor: t.accentLine,
            borderRadius: 16,
            borderWidth: 1,
            maxWidth: "82%",
            paddingHorizontal: 14,
            paddingVertical: 10,
          }}
          testID={id}
        >
          <Text style={text.body}>{entry.text}</Text>
        </View>
      );
    case "claude":
      return (
        <View
          accessibilityLabel={
            entry.done
              ? `Claude: ${entry.text}`
              : `Claude, still writing: ${entry.text}`
          }
          accessible
          style={{ flexDirection: "row", gap: 10 }}
          testID={id}
        >
          <Text style={[text.body, { color: t.accentBright }]}>✻</Text>
          <Text style={[text.body, { flex: 1, lineHeight: 22 }]}>
            <Marked text={entry.text} />
            {entry.done ? null : (
              <Text style={{ color: t.accentBright }}> ▍</Text>
            )}
          </Text>
        </View>
      );
    case "step": {
      const looks = stepLook(t);
      const look = looks[entry.state] ?? looks.running;
      return (
        <View
          // One reading per step: "Read src/login.ts, done".
          accessibilityLabel={`${entry.name} ${entry.target}, ${look.word.toLowerCase()}`}
          accessible
          style={{ flexDirection: "row", gap: 8, paddingLeft: 24 }}
          testID={id}
        >
          <Text style={[text.mono, { color: look.color, fontSize: 12.5 }]}>
            {look.mark}
          </Text>
          <Text style={[text.mono, { fontSize: 12.5 }]}>{entry.name}</Text>
          <Text
            numberOfLines={1}
            style={[text.mono, { flex: 1, fontSize: 12.5 }]}
          >
            {entry.target}
          </Text>
        </View>
      );
    }
    case "report":
      return (
        <View
          style={{
            backgroundColor: t.card,
            borderColor: t.lineSoft,
            borderRadius: 14,
            borderWidth: 1,
            gap: 4,
            paddingHorizontal: 14,
            paddingVertical: 10,
          }}
          testID={id}
        >
          <Text
            style={{
              color: outcomeColor(t, entry.outcome),
              fontFamily: fonts.medium,
              fontSize: 12,
            }}
          >
            {entry.outcome}
          </Text>
          <Text style={text.body}>{entry.summary}</Text>
        </View>
      );
    case "asking":
      return (
        <View
          accessibilityLabel="Claude is asking"
          style={{
            backgroundColor: t.amberSoft,
            borderColor: t.amberLine,
            borderRadius: 14,
            borderWidth: 1,
            gap: 12,
            marginTop: 4,
            padding: 16,
          }}
          testID={id}
        >
          <View style={{ alignItems: "center", flexDirection: "row", gap: 8 }}>
            <Icon color={t.amberInk} name="question" size={14} />
            <Text style={[text.label, { color: t.amberInk, flexShrink: 1 }]}>
              {entry.header
                ? `Claude is asking · ${entry.header}`
                : "Claude is asking"}
            </Text>
          </View>
          <Text style={[text.title, { lineHeight: 22 }]}>{entry.question}</Text>
          {entry.options.length > 0 ? (
            <View style={{ gap: 6 }}>
              {entry.options.map((option, index) => (
                <View
                  // Two options can read the same: their place tells them apart.
                  // biome-ignore lint/suspicious/noArrayIndexKey: options never move
                  key={index}
                  style={{
                    backgroundColor: t.amberWell,
                    borderColor: t.amberWellLine,
                    borderRadius: 10,
                    borderWidth: 1,
                    paddingHorizontal: 12,
                    paddingVertical: 10,
                  }}
                >
                  <Text style={[text.bodyMuted, { color: t.ink1 }]}>
                    <Text style={{ color: t.amberInk, fontFamily: fonts.mono }}>
                      {index + 1}
                    </Text>
                    {`  ${option}`}
                  </Text>
                </View>
              ))}
            </View>
          ) : null}
        </View>
      );
    case "note":
      return (
        <Text
          style={[text.caption, { fontStyle: "italic", textAlign: "center" }]}
          testID={id}
        >
          {entry.text}
        </Text>
      );
    default:
      return null;
  }
}

/**
 * The question showing now, docked at the bottom where the message bar
 * was (typing is off while Claude asks): the question again and a full
 * width button for each choice, or Answer in the terminal when its choices
 * aren't known. How the last answer went shows above them.
 */
function AnswerSheet({
  answering,
  entry,
  line,
}: {
  answering: Answering;
  entry: Extract<ShownEntry, { kind: "asking" }>;
  line: Answered | null;
}) {
  const { t, text } = useLook();
  return (
    <View
      accessibilityLabel="Answer Claude"
      style={{
        backgroundColor: t.card,
        borderColor: t.amberLine,
        borderTopLeftRadius: 20,
        borderTopRightRadius: 20,
        borderTopWidth: 1,
        gap: 12,
        paddingBottom: 14,
        paddingHorizontal: 16,
        paddingTop: 14,
      }}
    >
      <View style={{ alignItems: "center", flexDirection: "row", gap: 8 }}>
        <Icon color={t.amberInk} name="question" size={16} />
        <Text style={[text.label, { color: t.amberInk, flexShrink: 1 }]}>
          Claude asks
        </Text>
      </View>
      <Text numberOfLines={3} style={[text.title, { lineHeight: 22 }]}>
        {entry.question}
      </Text>
      {line ? (
        <Text
          accessibilityLiveRegion="polite"
          style={[text.caption, { color: line.ok ? t.ink2 : t.red }]}
        >
          {line.line}
        </Text>
      ) : null}
      {entry.options.length > 0 ? (
        <Answers
          hostId={answering.hostId}
          onAnswered={answering.onAnswered}
          question={{ options: entry.options }}
          screenOn={false}
          sessionId={answering.sessionId}
          stacked
        />
      ) : (
        <Button
          icon="arrowRight"
          kind="amber"
          label="Answer in the terminal"
          onPress={answering.toTerminal}
          wide
        />
      )}
    </View>
  );
}

/** Why the message bar can't send now, or `null` when it can. */
function composeLine(
  asking: boolean,
  controller: boolean,
  mayType: boolean,
  connected: boolean
): string | null {
  if (!controller) {
    return "This phone may only watch.";
  }
  // Away first: what the computer last said of a question no longer holds.
  if (!connected) {
    return "Not connected to that computer: messages can't go now.";
  }
  if (asking) {
    return "Typing is off while Claude asks.";
  }
  return mayType ? null : "Not connected: messages can't go now.";
}

/** The bar below: a message to Claude, from a Controller. */
function Compose({
  asking,
  hostId,
  sessionId,
}: {
  asking: boolean;
  hostId: string;
  sessionId: string;
}) {
  const { t, text } = useLook();
  const [message, setMessage] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const summary = usePhone((state) => state.states[hostId]);
  const session = summary?.sessions.find((one) => one.id === sessionId);
  // The computer's word: this phone controls it and no question shows.
  const mayType = Boolean(session?.mayCompose);
  // Why it can't send, only when it can't: the computer's word decides.
  const line = mayType
    ? null
    : composeLine(
        asking,
        summary?.role === "controller",
        Boolean(session?.mayType),
        summary?.link === "connected"
      );
  const send = () => {
    if (!(mayType && message.trim())) {
      return;
    }
    const text = message;
    setMessage("");
    usePhone
      .getState()
      .sendMessage(hostId, sessionId, text)
      .then(() => setProblem(null))
      .catch((error: unknown) => {
        // Not sent: the words come back to try again.
        setMessage(text);
        setProblem(wordsOf(error));
      });
  };
  return (
    <View
      style={{
        backgroundColor: t.rail,
        borderTopColor: t.overlay,
        borderTopWidth: 1,
        gap: 8,
        paddingHorizontal: 12,
        paddingVertical: 10,
      }}
    >
      {line ? (
        <Text style={[text.caption, { color: t.ink2, paddingHorizontal: 4 }]}>
          {line}
        </Text>
      ) : null}
      {problem ? (
        <Text style={[text.caption, { color: t.red, paddingHorizontal: 4 }]}>
          {problem}
        </Text>
      ) : null}
      <View style={{ alignItems: "center", flexDirection: "row", gap: 8 }}>
        <TextInput
          accessibilityLabel="Message"
          editable={mayType}
          onChangeText={setMessage}
          onSubmitEditing={send}
          placeholder="Message Claude…"
          placeholderTextColor={t.muted}
          returnKeyType="send"
          style={{
            backgroundColor: t.card,
            borderColor: t.line,
            borderRadius: 22,
            borderWidth: 1,
            color: mayType ? t.ink : t.muted,
            flex: 1,
            fontFamily: fonts.regular,
            fontSize: 15,
            minHeight: 44,
            paddingHorizontal: 14,
          }}
          value={message}
        />
        <IconButton
          color={mayType ? t.onAccent : t.muted}
          disabled={!mayType}
          icon="send"
          label="Send"
          onPress={send}
          tint={mayType ? t.accent : t.overlay}
        />
      </View>
    </View>
  );
}

/**
 * The question showing now, on a phone that may answer it: the last entry
 * read when it is Claude's question (`read`), else one with nothing to read
 * (a folder-trust or permission prompt), made from what the computer says
 * of it (`unread`). `key` tells one question from the next.
 */
function questionShowing(
  entries: ShownEntry[] | undefined,
  session: SessionSummary | undefined
): { key: string | null; read?: ShownEntry; unread?: ShownEntry } {
  if (!(session?.dialogOpen && session.mayType)) {
    return { key: null };
  }
  const last = entries?.at(-1);
  if (last?.kind === "asking") {
    return { key: `${last.seq}:${last.question}`, read: last };
  }
  const question = askLine(session.question?.text);
  return {
    key: `-1:${question}`,
    unread: {
      header: "",
      kind: "asking",
      options: session.question?.options ?? [],
      question,
      seq: -1,
    },
  };
}

/**
 * The row above the older entries: a page on its way, a button for the
 * next (also asked for by scrolling near the top), or the session's start
 * once older entries were read to it. Nothing for a session that fits.
 */
function olderRow(
  summary: ReadableSummary | undefined,
  loading: boolean,
  askOlder: () => void,
  caption: StyleProp<TextStyle>
) {
  if (summary?.moreOlder) {
    return loading ? (
      <Text style={caption}>Loading older…</Text>
    ) : (
      <Button kind="ghost" label="Show older" onPress={askOlder} />
    );
  }
  return summary?.older.length ? (
    <Text style={caption}>The start of this session</Text>
  ) : null;
}

export function ReadableView({
  hostId,
  note,
  onTerminal,
  sessionId,
}: {
  hostId: string;
  /** Why the session couldn't be opened, if it couldn't. */
  note: string | null;
  /** Show the session's terminal. */
  onTerminal: () => void;
  sessionId: string;
}) {
  const { t, text } = useLook();
  const summary = usePhone(
    (state) => state.readable[readableKey(hostId, sessionId)]
  );
  const session = usePhone((state) =>
    state.states[hostId]?.sessions.find((one) => one.id === sessionId)
  );
  const dialogOpen = session?.dialogOpen;
  // What came of the last answer (how it went, or the computer's refusal),
  // and which question it answered.
  const [answered, setAnswered] = useState<
    (Answered & { question: string }) | null
  >(null);
  const scroll = useRef<ComponentRef<typeof ScrollView>>(null);
  const reduceMotion = useReduceMotion();
  const loadingOlder = usePhone(
    (state) => state.loadingOlder[readableKey(hostId, sessionId)] === true
  );
  const loadOlder = usePhone((state) => state.loadOlder);
  // One page at a time: none while one is on its way.
  const askOlder = () => {
    if (summary?.moreOlder && !loadingOlder) {
      loadOlder(hostId, sessionId);
    }
  };
  // Following the newest entry, until the person scrolls up to read.
  const following = useRef(true);

  const asking =
    Boolean(dialogOpen) || summary?.entries.at(-1)?.kind === "asking";
  const {
    key: showingKey,
    read,
    unread,
  } = questionShowing(summary?.entries, session);
  const answering: Answering = {
    hostId,
    toTerminal: onTerminal,
    onAnswered: (how) => setAnswered({ ...how, question: showingKey ?? "" }),
    sessionId,
  };
  const showing = read ?? unread;
  // How an answer went shows until another question does.
  const answerLine =
    answered && (!showingKey || answered.question === showingKey)
      ? answered
      : null;
  return (
    <View style={{ backgroundColor: t.bg, flex: 1 }}>
      <ScrollView
        accessibilityLabel="Conversation"
        contentContainerStyle={{ gap: 14, padding: 16 }}
        // Older entries come in above what shows without moving it; the
        // first child is the row above them.
        maintainVisibleContentPosition={{ minIndexForVisible: 1 }}
        // The newest entry stays in view as entries come, as on the desktop,
        // unless the person scrolled up to read.
        onContentSizeChange={() => {
          if (following.current) {
            scroll.current?.scrollToEnd({ animated: !reduceMotion });
          }
        }}
        onScroll={({ nativeEvent }) => {
          const { contentOffset, contentSize, layoutMeasurement } = nativeEvent;
          following.current =
            contentOffset.y + layoutMeasurement.height >=
            contentSize.height - FOLLOW_SLACK;
          if (contentOffset.y < OLDER_SLACK) {
            askOlder();
          }
        }}
        ref={scroll}
        scrollEventThrottle={100}
      >
        <View style={{ alignItems: "center" }}>
          {olderRow(summary, loadingOlder, askOlder, text.caption)}
        </View>
        {summary?.older.map((entry) => (
          <Entry
            entry={entry}
            id={`older-${entry.seq}`}
            key={`older-${entry.seq}`}
          />
        ))}
        {note ? <Text style={text.caption}>{note}</Text> : null}
        {summary || note ? null : (
          <View style={{ paddingTop: 96 }}>
            <Waiting label="Reading the conversation" />
          </View>
        )}
        {summary && summary.entries.length === 0 ? (
          <View style={{ alignItems: "center", gap: 6, paddingTop: 48 }}>
            <Text style={text.title}>Nothing said yet</Text>
            <Text style={[text.caption, { textAlign: "center" }]}>
              Claude's replies and each step it takes show here.
            </Text>
          </View>
        ) : null}
        {summary?.entries.map((entry) =>
          // The question showing is in the sheet below, once.
          entry === read ? null : <Entry entry={entry} key={entry.seq} />
        )}
        {answerLine && !showing ? (
          <Text
            style={[text.caption, { color: answerLine.ok ? t.ink2 : t.red }]}
          >
            {answerLine.line}
          </Text>
        ) : null}
      </ScrollView>
      {showing?.kind === "asking" ? (
        <AnswerSheet answering={answering} entry={showing} line={answerLine} />
      ) : (
        <Compose asking={asking} hostId={hostId} sessionId={sessionId} />
      )}
    </View>
  );
}
