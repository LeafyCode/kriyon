/**
 * Home: what needs you first (a question answered right here, or a turn
 * waiting for a reply), then what runs, then the idle sessions, newest
 * first, across every connected computer. Computers that aren't connected
 * take one line, which opens Computers. Every status is a word; colour
 * only repeats it. Fields Rust doesn't send yet (a question's text, the
 * running tool, a turn's summary and diff) simply don't show.
 */
import { useState } from "react";
import {
  Pressable,
  RefreshControl,
  ScrollView,
  Text,
  View,
} from "react-native";
import type {
  HostSummary,
  SessionSummary,
} from "../../../../src/remote/hostSummary.ts";
import type { PairedHost } from "../../modules/kriyon-native/index.ts";
import {
  Button,
  Card,
  Dot,
  Pill,
  ScreenHeader,
  TabBar,
  useLargeText,
  useLook,
  useNow,
} from "../kit.tsx";
import {
  type AnswerLine,
  answerLine,
  homeQuestionKey,
  lineUnder,
  questionShowing,
} from "../state/answer.ts";
import {
  homeLists,
  linkWords,
  needsYouCards,
  type Placed,
  pillFor,
  startHost,
} from "../state/home.ts";
import { noComputers, usePhone } from "../state/phone.ts";
import { fonts } from "../theme.ts";
import { Answers } from "./Answers.tsx";

/** How many idle sessions show before "Show all". */
const IDLE_SHOWN = 5;

/** Opens a session, on the view it should start on. */
function open(
  host: PairedHost,
  session: SessionSummary,
  view: "readable" | "terminal" = "readable"
) {
  usePhone.getState().show({
    hostId: host.hostId,
    kind: "session",
    sessionId: session.id,
    view,
  });
}

/** "MacBook Pro · api-server", or only the project with one computer. */
function placeOf(
  host: PairedHost,
  summary: HostSummary | undefined,
  session: SessionSummary,
  withComputer: boolean
) {
  const project = summary?.projects.find((p) => p.id === session.projectId);
  const name = summary?.hostName || host.name;
  if (!project) {
    return name;
  }
  return withComputer ? `${name} · ${project.name}` : project.name;
}

/** A section's heading, read with its count: "Running, 2". */
function Heading({ count, label }: { count?: number; label: string }) {
  const { t, text } = useLook();
  return (
    <View
      accessibilityLabel={count === undefined ? label : `${label}, ${count}`}
      accessibilityRole="header"
      accessible
      style={{
        alignItems: "center",
        flexDirection: "row",
        gap: 8,
        paddingHorizontal: 4,
      }}
    >
      <Text style={[text.title, { color: t.ink2 }]}>{label}</Text>
      {count === undefined ? null : (
        <Text style={[text.title, { color: t.muted, fontFamily: fonts.mono }]}>
          {count}
        </Text>
      )}
    </View>
  );
}

/** A card's top: what the session is, where, and its status in a word. */
function CardHead({
  dot,
  host,
  now,
  place,
  session,
}: {
  dot: string;
  host: PairedHost;
  now: number;
  place: string;
  session: SessionSummary;
}) {
  const { text } = useLook();
  const pill = pillFor(session, now);
  // Large text: the title gets the whole width, its pill goes beneath.
  const large = useLargeText();
  return (
    <Pressable
      accessibilityHint="Opens the session"
      accessibilityRole="button"
      onPress={() => open(host, session)}
      style={{ gap: 4, minHeight: 44 }}
    >
      <View style={{ alignItems: "center", flexDirection: "row", gap: 8 }}>
        <Dot color={dot} />
        <Text
          numberOfLines={large ? undefined : 2}
          style={[text.title, { flex: 1 }]}
        >
          {session.title}
        </Text>
        {large ? null : <Pill label={pill.label} tone={pill.tone} />}
      </View>
      {large ? (
        <View style={{ paddingLeft: 16 }}>
          <Pill align="flex-start" label={pill.label} tone={pill.tone} />
        </View>
      ) : null}
      <Text style={[text.caption, { paddingLeft: 16 }]}>{place}</Text>
    </Pressable>
  );
}

/**
 * Claude asking: its question and, on a Controller that knows the choices,
 * the choices themselves, answered from here. Otherwise Answer opens the
 * session, where the terminal shows the prompt.
 */
function AskingCard({
  host,
  now,
  place,
  session,
  summary,
}: {
  host: PairedHost;
  now: number;
  place: string;
  session: SessionSummary;
  summary: HostSummary | undefined;
}) {
  const { t, text } = useLook();
  const { question } = session;
  const [answered, setAnswered] = useState<AnswerLine | null>(null);
  const showingKey = questionShowing(undefined, session).key;
  // The card stays when Claude asks again at once: the line is not about
  // that question.
  const line = lineUnder(answered, showingKey);
  const here =
    summary?.role === "controller" && (question?.options.length ?? 0) > 0;
  const shown = question?.options.slice(0, 2) ?? [];
  const more = (question?.options.length ?? 0) - shown.length;
  return (
    <Card style={{ backgroundColor: t.amberSoft, borderColor: t.amberLine }}>
      <CardHead
        dot={t.amber}
        host={host}
        now={now}
        place={place}
        session={session}
      />
      {question ? <Text style={text.body}>{question.text}</Text> : null}
      {here && question ? (
        <Answers
          askedAt={session.questionAskedAt}
          hostId={host.hostId}
          onAnswered={(how) =>
            setAnswered(
              answerLine(
                how,
                showingKey,
                homeQuestionKey(host.hostId, session.id)
              )
            )
          }
          question={question}
          screenOn={false}
          sessionId={session.id}
          stacked
        />
      ) : (
        <>
          {shown.length > 0 ? (
            <View style={{ gap: 4 }}>
              {shown.map((option, index) => (
                <Text
                  // Two options can read the same: their place tells them apart.
                  // biome-ignore lint/suspicious/noArrayIndexKey: options never move
                  key={index}
                  style={[text.bodyMuted, { fontSize: 13 }]}
                >
                  <Text style={{ color: t.amberInk, fontFamily: fonts.mono }}>
                    {index + 1}
                  </Text>
                  {`  ${option}`}
                </Text>
              ))}
              {more > 0 ? (
                <Text style={text.caption}>{`+${more} more`}</Text>
              ) : null}
            </View>
          ) : null}
          <Button
            icon="arrowRight"
            kind="amber"
            label="Answer"
            onPress={() => open(host, session, "readable")}
          />
        </>
      )}
      {line ? (
        <Text
          accessibilityLiveRegion="polite"
          style={[text.caption, { color: line.ok ? t.ink2 : t.red }]}
        >
          {line.line}
        </Text>
      ) : null}
    </Card>
  );
}

function YourTurnCard({
  host,
  now,
  place,
  session,
}: {
  host: PairedHost;
  now: number;
  place: string;
  session: SessionSummary;
}) {
  const { t, text } = useLook();
  const { diff } = session;
  return (
    <Card>
      <CardHead
        dot={t.green}
        host={host}
        now={now}
        place={place}
        session={session}
      />
      {session.turnSummary ? (
        <Text style={text.bodyMuted}>{session.turnSummary}</Text>
      ) : null}
      <View style={{ alignItems: "center", flexDirection: "row", gap: 8 }}>
        {diff ? (
          <View
            accessibilityLabel={`${diff.files} files changed, ${diff.added} lines added, ${diff.removed} removed`}
            style={{
              backgroundColor: t.overlay,
              borderRadius: 14,
              flexDirection: "row",
              gap: 6,
              paddingHorizontal: 10,
              paddingVertical: 6,
            }}
          >
            <Text style={text.mono}>
              {diff.files === 1 ? "1 file" : `${diff.files} files`}
            </Text>
            <Text
              style={[text.mono, { color: t.greenInk }]}
            >{`+${diff.added}`}</Text>
            <Text
              style={[text.mono, { color: t.red }]}
            >{`−${diff.removed}`}</Text>
          </View>
        ) : null}
        <View style={{ flex: 1 }} />
        <Button label="Reply" onPress={() => open(host, session)} />
      </View>
    </Card>
  );
}

/** A session row: its title, where it is (or what it runs), its word. */
function Row({
  last,
  now,
  place,
  placed: { host, session },
}: {
  last: boolean;
  now: number;
  place: string;
  placed: Placed<PairedHost>;
}) {
  const { t, text } = useLook();
  const pill = pillFor(session, now);
  const running = pill.tone === "blue";
  const large = useLargeText();
  return (
    <Pressable
      accessibilityRole="button"
      onPress={() => open(host, session)}
      style={({ pressed }) => ({
        alignItems: large ? "flex-start" : "center",
        backgroundColor: pressed ? t.overlay : "transparent",
        borderBottomColor: t.lineSoft,
        borderBottomWidth: last ? 0 : 1,
        flexDirection: large ? "column" : "row",
        gap: large ? 6 : 12,
        minHeight: 56,
        paddingHorizontal: 16,
        paddingVertical: 12,
      })}
    >
      <View style={{ flex: large ? undefined : 1, gap: 3, minWidth: 0 }}>
        <Text style={[text.body, { color: t.ink }]}>{session.title}</Text>
        {running && session.activity ? (
          <Text numberOfLines={1} style={[text.mono, { color: t.accentInk }]}>
            {session.activity}
          </Text>
        ) : (
          <Text numberOfLines={1} style={text.caption}>
            {place}
          </Text>
        )}
      </View>
      <Pill
        align={large ? "flex-start" : "center"}
        label={pill.label}
        tone={pill.tone}
      />
    </Pressable>
  );
}

/** Rows in one card. */
function Rows({
  now,
  placeFor,
  rows,
}: {
  now: number;
  placeFor: (placed: Placed<PairedHost>) => string;
  rows: Placed<PairedHost>[];
}) {
  const { t } = useLook();
  return (
    <View
      style={{
        backgroundColor: t.card,
        borderColor: t.lineSoft,
        borderRadius: 16,
        borderWidth: 1,
        overflow: "hidden",
      }}
    >
      {rows.map((placed, index) => (
        <Row
          key={`${placed.host.hostId}/${placed.session.id}`}
          last={index === rows.length - 1}
          now={now}
          place={placeFor(placed)}
          placed={placed}
        />
      ))}
    </View>
  );
}

/** The computers that aren't connected, in one line that opens Computers. */
function Away({
  hosts,
  now,
  states,
}: {
  hosts: PairedHost[];
  now: number;
  states: Record<string, HostSummary>;
}) {
  const { t, text } = useLook();
  const [one] = hosts;
  const dialingSince = usePhone((state) =>
    one ? state.dialingSince[one.hostId] : undefined
  );
  const title =
    hosts.length === 1
      ? states[one.hostId]?.hostName || one.name
      : `${hosts.length} computers not connected`;
  const line =
    hosts.length === 1
      ? linkWords(states[one.hostId], now, dialingSince)
      : "Kriyon keeps trying. Pull down to try now.";
  return (
    <Pressable
      accessibilityHint="Opens Computers"
      accessibilityRole="button"
      onPress={() => usePhone.getState().show({ kind: "computers" })}
      style={{
        alignItems: "center",
        backgroundColor: t.card,
        borderColor: t.lineSoft,
        borderRadius: 16,
        borderWidth: 1,
        flexDirection: "row",
        gap: 12,
        minHeight: 56,
        paddingHorizontal: 16,
        paddingVertical: 12,
      }}
    >
      <View style={{ flex: 1, gap: 2 }}>
        <Text style={[text.body, { color: t.ink2 }]}>{title}</Text>
        <Text style={text.caption}>{line}</Text>
      </View>
      <Text
        accessibilityElementsHidden
        importantForAccessibility="no"
        style={[text.title, { color: t.muted }]}
      >
        ›
      </Text>
    </Pressable>
  );
}

export function HomeScreen() {
  const hosts = usePhone((state) => state.hosts);
  const none = usePhone(noComputers);
  const states = usePhone((state) => state.states);
  const { refresh, show } = usePhone.getState();
  const { t, text } = useLook();
  // Pulled down: every computer is dialed at once. The spinner shows a
  // moment, as the links answer on their own.
  const [pulled, setPulled] = useState(false);
  const pull = () => {
    setPulled(true);
    refresh();
    setTimeout(() => setPulled(false), 800);
  };
  // Each second while a running clock shows ("Running 3:12"), else each 30 s.
  const clock = Object.values(states).some((summary) =>
    summary.sessions.some((one) => Boolean(one.runningSinceMs))
  );
  const now = useNow(clock ? 1000 : 30_000);
  const [allIdle, setAllIdle] = useState(false);
  const cards = needsYouCards(hosts, states);
  const { away, idle, running } = homeLists(hosts, states);
  const connected = hosts.length - away.length;
  const placeFor = ({ host, session }: Placed<PairedHost>) =>
    placeOf(host, states[host.hostId], session, connected > 1);
  const starter = startHost(hosts, states);
  const idleShown = allIdle ? idle : idle.slice(0, IDLE_SHOWN);
  const nothing =
    hosts.length > 0 &&
    connected > 0 &&
    cards.length + running.length + idle.length === 0;
  return (
    <View style={{ backgroundColor: t.bg, flex: 1 }}>
      <ScrollView
        contentContainerStyle={{
          gap: 24,
          paddingBottom: 32,
          paddingHorizontal: 16,
          paddingTop: 12,
        }}
        refreshControl={
          <RefreshControl
            colors={[t.accentBright]}
            onRefresh={pull}
            progressBackgroundColor={t.card}
            refreshing={pulled}
            tintColor={t.accentBright}
          />
        }
        style={{ flex: 1 }}
        testID="home-scroll"
      >
        <ScreenHeader
          action={
            starter ? (
              <Button
                accessibilityLabel={`New session on ${states[starter.hostId]?.hostName || starter.name}`}
                icon="plus"
                label="New session"
                onPress={() => show({ hostId: starter.hostId, kind: "new" })}
              />
            ) : null
          }
          title="Sessions"
        />

        {none ? (
          <Card style={{ alignItems: "flex-start" }}>
            <Text style={text.title}>No computers yet.</Text>
            <Text style={text.bodyMuted}>
              Pair a computer to see its sessions here: on the computer, open
              Settings › Remote access › Pair a device.
            </Text>
            <Button
              label="Pair a computer"
              onPress={() => show({ kind: "pair" })}
            />
          </Card>
        ) : null}

        {cards.length > 0 ? (
          <View style={{ gap: 10 }}>
            <View
              // A heading read with its count: "Needs you, 2".
              accessibilityLabel={`Needs you, ${cards.length}`}
              accessibilityRole="header"
              accessible
              style={{
                alignItems: "center",
                flexDirection: "row",
                gap: 8,
                paddingHorizontal: 4,
              }}
            >
              <Text style={text.h2}>Needs you</Text>
              <View
                style={{
                  alignItems: "center",
                  backgroundColor: t.amberFill,
                  borderRadius: 12,
                  justifyContent: "center",
                  minHeight: 24,
                  minWidth: 24,
                  paddingHorizontal: 7,
                }}
              >
                <Text
                  style={{
                    color: t.onAmber,
                    fontFamily: fonts.bold,
                    fontSize: 13,
                  }}
                >
                  {cards.length}
                </Text>
              </View>
            </View>
            {cards.map(({ host, kind, session }) => {
              const key = `${host.hostId}/${session.id}`;
              const place = placeFor({ host, session });
              return kind === "asking" ? (
                <AskingCard
                  host={host}
                  key={key}
                  now={now}
                  place={place}
                  session={session}
                  summary={states[host.hostId]}
                />
              ) : (
                <YourTurnCard
                  host={host}
                  key={key}
                  now={now}
                  place={place}
                  session={session}
                />
              );
            })}
          </View>
        ) : null}

        {running.length > 0 ? (
          <View style={{ gap: 10 }}>
            <Heading count={running.length} label="Running" />
            <Rows now={now} placeFor={placeFor} rows={running} />
          </View>
        ) : null}

        {idle.length > 0 ? (
          <View style={{ gap: 10 }}>
            <Heading count={idle.length} label="Idle" />
            <Rows now={now} placeFor={placeFor} rows={idleShown} />
            {idle.length > IDLE_SHOWN ? (
              <Button
                accessibilityLabel={
                  allIdle
                    ? "Show fewer idle sessions"
                    : "Show all idle sessions"
                }
                kind="ghost"
                label={allIdle ? "Show fewer" : `Show all ${idle.length}`}
                onPress={() => setAllIdle((all) => !all)}
                wide
              />
            ) : null}
          </View>
        ) : null}

        {nothing ? (
          <Card style={{ alignItems: "flex-start" }}>
            <Text style={text.title}>No sessions yet.</Text>
            <Text style={text.bodyMuted}>
              Start one here, or on the computer: it shows up here as it starts.
            </Text>
          </Card>
        ) : null}

        {away.length > 0 ? (
          <Away hosts={away} now={now} states={states} />
        ) : null}
      </ScrollView>
      <TabBar current="home" onChange={(tab) => show({ kind: tab })} />
    </View>
  );
}
