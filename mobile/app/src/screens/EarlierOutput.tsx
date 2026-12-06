/**
 * A session's earlier output ("Show earlier output", spec §6): what
 * scrolled past in its terminal, as the computer kept it (its last 4 MB),
 * over the live terminal and apart from it. Read-only: its own terminal
 * page draws it at the session's width and scrolls through every line;
 * nothing typed goes to it, and its page never sets the session's size.
 */
import { useReducer, useRef, useState } from "react";
import { StyleSheet, Text, View } from "react-native";
import { terminalTheme } from "../../../../src/theme/terminalTheme.ts";
import { Button, useLook, WaitingCover } from "../kit.tsx";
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
  // What is on its way, until the page says it has drawn it: asked for,
  // then drawn on a fresh page, never a blank panel meanwhile.
  const [waiting, setWaiting] = useState<string | null>(null);
  // The phone ended the page's process (it can hold 4 MB of output): a new
  // page is made, which draws the output again.
  const [pageMade, makePageAgain] = useReducer((made: number) => made + 1, 0);
  const pageEnded = () => {
    setWaiting("Getting the earlier output");
    makePageAgain();
  };
  const shownHere =
    earlier?.hostId === hostId && earlier.sessionId === sessionId;
  const asked = shownHere && earlier.bytes === null;
  if (asked && waiting === null) {
    setWaiting("Getting the earlier output");
  }
  if (!shownHere) {
    if (waiting !== null) {
      setWaiting(null);
    }
    return null;
  }
  const { bytes, cols, error, gettingAll, older } = earlier;
  let words: string | null = null;
  if (error) {
    words = error;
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
            onPress={() => {
              setWaiting("Getting all the earlier output");
              showEarlier(hostId, sessionId, true);
            }}
          />
        </View>
      ) : null}
      {words ? (
        <Text style={[text.caption, { padding: 16 }]}>{words}</Text>
      ) : null}
      {words || bytes === null ? null : (
        <View style={{ flex: 1, paddingHorizontal: 10 }}>
          <Page
            accessibilityLabel="Earlier output"
            // A new answer (all of it, say) is drawn on a fresh page.
            key={`${pageMade}-${older}-${bytes?.length ?? 0}`}
            onContentProcessDidTerminate={pageEnded}
            onMessage={(event) => {
              // Ready, and drawn: its size is never the session's.
              const kind = readPageMessage(event.nativeEvent.data)?.type;
              if (kind === "ready") {
                page.current?.injectJavaScript(
                  `window.kriyon.theme(${JSON.stringify(palette)});window.kriyon.fit(true);window.kriyon.history(${cols},"${bytes}");true;`
                );
              } else if (kind === "drawn") {
                setWaiting(null);
              }
            }}
            onRenderProcessGone={pageEnded}
            ref={page}
            source={PAGE_SOURCE}
            style={{ backgroundColor: t.bg }}
            textZoom={100}
          />
        </View>
      )}
      {waiting && !words ? (
        // Over the page while it draws: the page shows only once whole.
        <WaitingCover label={waiting} top={52} />
      ) : null}
    </View>
  );
}
