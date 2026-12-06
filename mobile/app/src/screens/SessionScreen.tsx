/**
 * A session on a paired computer, in one of the plan's two views: the
 * readable view (Claude's messages at phone width; it doesn't touch the
 * terminal's size), shown first, and the real terminal. A session with no
 * entries to read shows its terminal, saying why; Readable tries again.
 */
import { memo, useCallback, useEffect, useLayoutEffect, useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import type { SessionSummary } from "../../../../src/remote/hostSummary.ts";
import { Button, Icon, Pill, Segmented, TopBar, useLook } from "../kit.tsx";
import { kindOf, type Tone, unreachableLine } from "../state/home.ts";
import { readableKey, usePhone } from "../state/phone.ts";
import { wordsOf } from "../state/words.ts";
import { fonts } from "../theme.ts";
import { ReadableView } from "./ReadableView.tsx";
import { TerminalView } from "./TerminalView.tsx";

// Drawn again only when what they show changes, never because the other
// view was chosen: a long conversation is hundreds of entries, and drawing
// them all on each switch held the tap up for most of a second.
const ReadableShown = memo(ReadableView);
const TerminalShown = memo(TerminalView);

type View_ = "readable" | "terminal";

/** The header's word for a session, as the design shows it. */
const HEADER_WORDS: Record<
  ReturnType<typeof kindOf>,
  { label: string; tone: Tone }
> = {
  asking: { label: "Asking", tone: "amber" },
  idle: { label: "Idle", tone: "plain" },
  running: { label: "Running", tone: "blue" },
  yourTurn: { label: "Your turn", tone: "green" },
};

/** The header's pill: how the session stands. */
function headerWord(
  session: SessionSummary | undefined
): { label: string; tone: Tone } | null {
  if (!session) {
    return null;
  }
  return HEADER_WORDS[kindOf(session)];
}

/** The terminal's Fit width switch: the computer's columns in the
 *  phone's width, or at full size, scrolling sideways. */
function FitSwitch() {
  const { t } = useLook();
  const on = usePhone((state) => state.terminalFit);
  return (
    <Pressable
      accessibilityLabel="Fit width"
      accessibilityRole="switch"
      accessibilityState={{ checked: on }}
      hitSlop={4}
      onPress={() => usePhone.getState().setTerminalFit(!on)}
      style={{
        alignItems: "center",
        backgroundColor: on ? t.accentSoft : "transparent",
        borderColor: on ? t.accentLine : t.lineStrong,
        borderRadius: 18,
        borderWidth: 1,
        flexDirection: "row",
        gap: 4,
        minHeight: 36,
        paddingHorizontal: 10,
      }}
    >
      {on ? <Icon color={t.accentInk} name="check" size={14} /> : null}
      <Text
        style={{
          color: on ? t.accentInk : t.ink2,
          fontFamily: fonts.medium,
          fontSize: 13,
        }}
      >
        Fit width
      </Text>
    </Pressable>
  );
}

/**
 * While its computer can't be reached: says so plainly, with a way to dial
 * it now. Nothing while connected.
 */
function Unreachable({ hostId }: { hostId: string }) {
  const { t, text } = useLook();
  const line = usePhone((state) => unreachableLine(state.states[hostId]));
  if (!line) {
    return null;
  }
  return (
    <View
      style={{
        alignItems: "center",
        backgroundColor: t.rail,
        borderBottomColor: t.overlay,
        borderBottomWidth: 1,
        flexDirection: "row",
        gap: 10,
        paddingHorizontal: 16,
        paddingVertical: 6,
      }}
    >
      <Text style={[text.caption, { color: t.amberInk, flex: 1 }]}>{line}</Text>
      <Button
        kind="ghost"
        label="Reconnect now"
        onPress={() => usePhone.getState().refresh()}
      />
    </View>
  );
}

/**
 * One of the session's views, filling the space; when not `shown`, still
 * laid out but out of sight, out of reach of touch and of screen readers.
 * Their order never changes (no zIndex): Android re-attaches a view whose
 * order changes, and the terminal's web view then draws itself again.
 */
function Layer({
  children,
  shown,
}: {
  children: React.ReactNode;
  shown: boolean;
}) {
  return (
    <View
      accessibilityElementsHidden={!shown}
      importantForAccessibility={shown ? "auto" : "no-hide-descendants"}
      pointerEvents={shown ? "auto" : "none"}
      style={[StyleSheet.absoluteFill, { opacity: shown ? 1 : 0 }]}
    >
      {children}
    </View>
  );
}

export function SessionScreen({
  hostId,
  sessionId,
  initialView = "readable",
}: {
  hostId: string;
  initialView?: View_;
  sessionId: string;
}) {
  const { t, text } = useLook();
  const [view, setView] = useState<View_>(initialView);
  const session = usePhone((state) =>
    state.states[hostId]?.sessions.find((one) => one.id === sessionId)
  );
  const place = usePhone((state) => {
    const summary = state.states[hostId];
    const name =
      summary?.hostName || state.hosts.find((h) => h.hostId === hostId)?.name;
    const project = summary?.projects.find(
      (p) => p.id === session?.projectId
    )?.name;
    return [name, project].filter(Boolean).join(" · ");
  });
  // Why there are no entries: the terminal shows instead.
  const unavailable = usePhone(
    (state) => state.readable[readableKey(hostId, sessionId)]?.unavailable
  );
  const readable = view === "readable" && !unavailable;
  // The terminal, once shown, is kept: its page loads the whole terminal.
  const [terminalMade, setTerminalMade] = useState(!readable);
  if (!(readable || terminalMade)) {
    setTerminalMade(true);
  }
  const { retryReadable, show } = usePhone.getState();
  // Open while shown, read first, whichever view: switching turns its
  // screen on and off (the terminal's), never closing it. A layout effect,
  // so the open is asked before a terminal shown first asks for its screen
  // (a child's effects run before its parent's; layout effects before all).
  const [note, setNote] = useState<string | null>(null);
  useLayoutEffect(() => {
    const { closeReadable, openReadable } = usePhone.getState();
    openReadable(hostId, sessionId, initialView === "readable").catch(
      (error: unknown) => setNote(wordsOf(error))
    );
    return () => {
      closeReadable(hostId, sessionId).catch(() => undefined);
    };
  }, [hostId, sessionId, initialView]);
  // Its entries cross the link only while the readable view is chosen.
  useEffect(() => {
    usePhone.getState().readEntries(hostId, sessionId, view === "readable");
  }, [hostId, sessionId, view]);
  // Leaving the session forgets why it had no entries: back, it reads afresh.
  useEffect(
    () => () => usePhone.getState().forgetReadable(hostId, sessionId),
    [hostId, sessionId]
  );
  const toTerminal = useCallback(() => setView("terminal"), []);
  const word = headerWord(session);
  return (
    <View style={{ backgroundColor: t.bg, flex: 1 }}>
      <View
        style={{
          backgroundColor: t.rail,
          borderBottomColor: t.overlay,
          borderBottomWidth: 1,
          gap: 10,
          paddingBottom: 10,
          paddingHorizontal: 8,
          paddingTop: 4,
        }}
      >
        <TopBar
          back={() => show({ kind: "home" })}
          right={
            <View
              style={{ alignItems: "center", flexDirection: "row", gap: 6 }}
            >
              {readable ? null : <FitSwitch />}
              {word ? <Pill label={word.label} tone={word.tone} /> : null}
            </View>
          }
          subtitle={place || undefined}
          title={session?.title ?? "Session"}
        />
        <View style={{ paddingHorizontal: 8 }}>
          <Segmented
            label="View"
            onChange={(next) => {
              if (next === "readable") {
                retryReadable(hostId, sessionId);
              }
              setView(next);
            }}
            options={[
              { label: "Readable", value: "readable" },
              { label: "Terminal", value: "terminal" },
            ]}
            value={readable ? "readable" : "terminal"}
          />
        </View>
      </View>
      <Unreachable hostId={hostId} />
      {/* Both views stay made and laid out once shown, the one not chosen
          only out of sight: made again, each would wait on the computer from
          the start, and laid out again (display: none), a long conversation
          held the switch up for most of a second. */}
      <View style={{ flex: 1 }}>
        <Layer shown={readable}>
          <ReadableShown
            hostId={hostId}
            note={note}
            onTerminal={toTerminal}
            sessionId={sessionId}
          />
        </Layer>
        {terminalMade || !readable ? (
          <Layer shown={!readable}>
            {view === "readable" && unavailable ? (
              <Text style={[text.caption, { color: t.ink2, padding: 16 }]}>
                {unavailable}
              </Text>
            ) : null}
            <TerminalShown
              hostId={hostId}
              sessionId={sessionId}
              shown={!readable}
            />
          </Layer>
        ) : null}
      </View>
    </View>
  );
}
