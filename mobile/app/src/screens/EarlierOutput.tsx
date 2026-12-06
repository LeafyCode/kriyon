/**
 * A session's earlier output ("Show earlier output", spec §6): what
 * scrolled past in its terminal, as the computer kept it (its last 4 MB),
 * over the live terminal and apart from it. Read-only: its own terminal
 * page draws it at the session's width and scrolls through every line;
 * nothing typed goes to it, and its page never sets the session's size.
 */
import { useRef } from "react";
import { StyleSheet, Text, View } from "react-native";
import { terminalTheme } from "../../../../src/theme/terminalTheme.ts";
import { Button, useLook } from "../kit.tsx";
import { olderWords, usePhone } from "../state/phone.ts";
import { PAGE_SOURCE, Page, type PageHandle } from "../terminal/Page.tsx";
import { readPageMessage } from "../terminal/protocol.ts";
import { useDesktopTheme } from "../theme.ts";

export function EarlierOutput({
  hostId,
  sessionId,
}: {
  hostId: string;
  sessionId: string;
}) {
  const { t, text } = useLook();
  const earlier = usePhone((state) => state.earlier);
  const closeEarlier = usePhone((state) => state.closeEarlier);
  const showEarlier = usePhone((state) => state.showEarlier);
  const page = useRef<PageHandle>(null);
  const desktop = useDesktopTheme();
  if (earlier?.hostId !== hostId || earlier.sessionId !== sessionId) {
    return null;
  }
  const { bytes, cols, error, gettingAll, older } = earlier;
  let words: string | null = null;
  if (error) {
    words = error;
  } else if (bytes === null) {
    words = "Getting the earlier output…";
  } else if (bytes === "") {
    words = "Nothing earlier: the computer kept no output before this screen.";
  }
  const palette = JSON.stringify({
    ...terminalTheme(desktop),
    background: t.bg,
  });
  return (
    <View style={[StyleSheet.absoluteFill, { backgroundColor: t.bg }]}>
      <View
        style={{
          alignItems: "center",
          flexDirection: "row",
          gap: 10,
          minHeight: 44,
          paddingHorizontal: 16,
          paddingVertical: 4,
        }}
      >
        <Text accessibilityRole="header" style={[text.title, { flex: 1 }]}>
          Earlier output
        </Text>
        <Button kind="ghost" label="Close" onPress={closeEarlier} />
      </View>
      {older > 0 && !words ? (
        <View
          style={{
            alignItems: "center",
            flexDirection: "row",
            gap: 10,
            paddingHorizontal: 16,
            paddingBottom: 4,
          }}
        >
          <Text style={[text.caption, { flex: 1 }]}>{olderWords(older)}</Text>
          <Button
            disabled={gettingAll}
            kind="ghost"
            label={gettingAll ? "Getting all…" : "Show all"}
            onPress={() => showEarlier(hostId, sessionId, true)}
          />
        </View>
      ) : null}
      {words ? (
        <Text style={[text.caption, { padding: 16 }]}>{words}</Text>
      ) : (
        <View style={{ flex: 1, paddingHorizontal: 10 }}>
          <Page
            accessibilityLabel="Earlier output"
            // A new answer (all of it, say) is drawn on a fresh page.
            key={`${older}-${bytes?.length ?? 0}`}
            onMessage={(event) => {
              // Only its readiness counts: its size is never the session's.
              if (readPageMessage(event.nativeEvent.data)?.type === "ready") {
                page.current?.injectJavaScript(
                  `window.kriyon.theme(${JSON.stringify(palette)});window.kriyon.fit(true);window.kriyon.history(${cols},"${bytes}");true;`
                );
              }
            }}
            originWhitelist={["about:blank"]}
            ref={page}
            source={PAGE_SOURCE}
            style={{ backgroundColor: t.bg }}
            textZoom={100}
          />
        </View>
      )}
    </View>
  );
}
