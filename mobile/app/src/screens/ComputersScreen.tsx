/**
 * Computers: each paired computer, connected ones first, with how it is
 * linked, its Claude plan use, its projects, and New session and Browse
 * folders. A computer's details (when it was paired, this phone's role)
 * open under its name, with Forget there, one computer at a time. Pair
 * adds another.
 */
import { useState } from "react";
import { Pressable, ScrollView, Text, View } from "react-native";
import type {
  HostSummary,
  PlanUsage,
} from "../../../../src/remote/hostSummary.ts";
import type { PairedHost } from "../../modules/kriyon-native/index.ts";
import {
  Button,
  Card,
  Dot,
  Icon,
  ScreenHeader,
  TabBar,
  useLargeText,
  useLook,
  useNow,
} from "../kit.tsx";
import { linkWords, projectChoices, roleWord } from "../state/home.ts";
import { noComputers, usePhone } from "../state/phone.ts";
import { wordsOf } from "../state/words.ts";
import { fonts } from "../theme.ts";

/** "13 Nov": when a computer was paired. */
function pairedOn(ms: number): string {
  return new Date(ms).toLocaleDateString(undefined, {
    day: "numeric",
    month: "short",
  });
}

/** A computer's Claude plan use in its window, when it says. */
function UsageBar({ usage }: { usage: PlanUsage }) {
  const { t, text } = useLook();
  const percent = Math.round(usage.usedPercent);
  const resets = usage.resetsAtMs
    ? ` · resets ${new Date(usage.resetsAtMs).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`
    : "";
  return (
    <View style={{ gap: 6 }}>
      <View
        style={{
          flexDirection: "row",
          flexWrap: "wrap",
          gap: 8,
          justifyContent: "space-between",
        }}
      >
        <Text style={text.small}>{`Claude usage · ${usage.window}`}</Text>
        <Text style={[text.small, { fontFamily: fonts.mono }]}>
          {`${percent}%${resets}`}
        </Text>
      </View>
      <View
        accessibilityLabel={`${percent} percent used`}
        accessibilityRole="image"
        style={{
          backgroundColor: t.overlay,
          borderRadius: 3,
          height: 6,
          overflow: "hidden",
        }}
      >
        <View
          style={{
            backgroundColor: t.accentBright,
            height: "100%",
            width: `${Math.min(100, Math.max(0, usage.usedPercent))}%`,
          }}
        />
      </View>
    </View>
  );
}

function Computer({
  host,
  now,
  summary,
}: {
  host: PairedHost;
  now: number;
  summary: HostSummary | undefined;
}) {
  const { t, text } = useLook();
  const [details, setDetails] = useState(false);
  // Why Forget didn't happen, in the store's own words.
  const [problem, setProblem] = useState<string | null>(null);
  const large = useLargeText();
  const mayBrowse = usePhone((state) => !state.noFolderPicker[host.hostId]);
  const dialingSince = usePhone((state) => state.dialingSince[host.hostId]);
  const { browseFolders, forget, show } = usePhone.getState();
  const connected = summary?.link === "connected";
  const name = summary?.hostName || host.name;
  const role = roleWord(summary?.role ?? null);
  const projects = connected && summary ? projectChoices(summary) : [];
  const mayStart = connected && Boolean(summary?.mayStart);
  return (
    <Card style={{ gap: 14 }}>
      <Pressable
        accessibilityHint="Shows when it was paired, and Forget"
        accessibilityRole="button"
        accessibilityState={{ expanded: details }}
        onPress={() => setDetails((shown) => !shown)}
        style={{
          alignItems: "center",
          flexDirection: "row",
          gap: 10,
          minHeight: 44,
        }}
      >
        <View style={{ flex: 1, gap: 2 }}>
          <Text
            accessibilityRole="header"
            style={[text.title, { color: connected ? t.ink : t.ink2 }]}
          >
            {name}
          </Text>
          <View style={{ alignItems: "center", flexDirection: "row", gap: 6 }}>
            {connected ? <Dot color={t.green} size={6} /> : null}
            <Text style={[text.caption, { color: t.ink2 }]}>
              {linkWords(summary, now, dialingSince)}
            </Text>
          </View>
        </View>
        <Icon color={t.muted} name="chevronDown" size={18} />
      </Pressable>

      {details ? (
        <View
          style={{
            alignItems: "center",
            backgroundColor: t.rail,
            borderRadius: 12,
            flexDirection: "row",
            flexWrap: "wrap",
            gap: 10,
            justifyContent: "space-between",
            paddingHorizontal: 12,
            paddingVertical: 8,
          }}
        >
          <Text style={text.caption}>
            {[`Paired ${pairedOn(host.pairedAtMs)}`, role]
              .filter(Boolean)
              .join(" · ")}
          </Text>
          <Button
            accessibilityLabel={`Forget ${name}`}
            kind="danger"
            label="Forget"
            onPress={() => {
              setProblem(null);
              forget(host.hostId).catch((error: unknown) =>
                setProblem(wordsOf(error))
              );
            }}
          />
          {problem ? (
            <Text
              accessibilityRole="alert"
              style={[text.caption, { color: t.red, width: "100%" }]}
            >
              {problem}
            </Text>
          ) : null}
        </View>
      ) : null}

      {connected && summary?.usage ? <UsageBar usage={summary.usage} /> : null}

      {projects.length > 0 ? (
        <View>
          {projects.map((project, index) => (
            <Pressable
              accessibilityHint={
                mayStart ? "Starts a new session in this project" : undefined
              }
              accessibilityLabel={`${project.name}, ${project.note}`}
              accessibilityRole={mayStart ? "button" : undefined}
              disabled={!mayStart}
              key={project.id}
              onPress={() => {
                show({ hostId: host.hostId, kind: "new" });
                usePhone.setState({ newSessionProject: project.id });
              }}
              style={({ pressed }) => ({
                alignItems: large ? "flex-start" : "center",
                borderBottomColor: t.lineSoft,
                borderBottomWidth: index === projects.length - 1 ? 0 : 1,
                flexDirection: large ? "column" : "row",
                gap: large ? 2 : 12,
                minHeight: 44,
                opacity: pressed ? 0.7 : 1,
                paddingVertical: 8,
              })}
            >
              <Text
                numberOfLines={large ? undefined : 1}
                style={[text.body, large ? null : { flex: 1 }]}
              >
                {project.name}
              </Text>
              <Text style={text.caption}>{project.note}</Text>
              {mayStart && !large ? (
                <Icon color={t.muted} name="plus" size={16} />
              ) : null}
            </Pressable>
          ))}
        </View>
      ) : null}

      {mayStart ? (
        <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 8 }}>
          <Button
            accessibilityLabel={`New session on ${name}`}
            label="New session"
            onPress={() => show({ hostId: host.hostId, kind: "new" })}
            style={{ flexGrow: 1 }}
          />
          {mayBrowse ? (
            <Button
              accessibilityLabel={`Browse folders on ${name}`}
              kind="soft"
              label="Browse folders"
              onPress={() => {
                show({ hostId: host.hostId, kind: "new" });
                browseFolders(host.hostId).catch(() => undefined);
              }}
              style={{ flexGrow: 1 }}
            />
          ) : null}
        </View>
      ) : null}
    </Card>
  );
}

export function ComputersScreen() {
  const hosts = usePhone((state) => state.hosts);
  const none = usePhone(noComputers);
  const states = usePhone((state) => state.states);
  const { show } = usePhone.getState();
  const { t, text } = useLook();
  const now = useNow();
  // Connected first: the ones you can work on now.
  const ordered = [
    ...hosts.filter((host) => states[host.hostId]?.link === "connected"),
    ...hosts.filter((host) => states[host.hostId]?.link !== "connected"),
  ];
  return (
    <View style={{ backgroundColor: t.bg, flex: 1 }}>
      <ScrollView
        contentContainerStyle={{
          gap: 16,
          paddingBottom: 32,
          paddingHorizontal: 16,
          paddingTop: 12,
        }}
        style={{ flex: 1 }}
      >
        <ScreenHeader
          action={
            <Button
              accessibilityLabel="Pair a computer"
              icon="plus"
              kind="soft"
              label="Pair"
              onPress={() => show({ kind: "pair" })}
            />
          }
          title="Computers"
        />
        {none ? (
          <Text style={[text.bodyMuted, { paddingHorizontal: 4 }]}>
            No computers yet. On the computer, open Settings › Remote access ›
            Pair a device, then tap Pair.
          </Text>
        ) : null}
        {ordered.map((host) => (
          <Computer
            host={host}
            key={host.hostId}
            now={now}
            summary={states[host.hostId]}
          />
        ))}
        {hosts.length > 0 ? (
          <Text style={[text.caption, { paddingHorizontal: 4 }]}>
            Forgetting a computer here stops this phone. To cut a lost phone
            off, remove it on the computer.
          </Text>
        ) : null}
      </ScrollView>
      <TabBar current="computers" onChange={(tab) => show({ kind: tab })} />
    </View>
  );
}
