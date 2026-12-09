/**
 * A session's real terminal: xterm.js in a web view (the terminal page),
 * fed by the session's stream from Rust, in the phone's light or dark. A
 * Controller types straight in, with no control to take (ADR-0063): the
 * type field and the extra keys (esc, tab, ctrl, arrows) send to the
 * computer, and while Claude asks, its choices answer it instead. A Viewer
 * only watches. It dims with typing off while the link is down. It shows
 * the computer's columns, shrunk to fit the phone's width unless the
 * person turns that off (then it scrolls sideways).
 */
import { useEffect, useReducer, useRef, useState } from "react";
import { Pressable, Text, TextInput, View } from "react-native";
import { mayAnswer, type Typing } from "../../../../src/remote/hostSummary.ts";
import {
  askLine,
  decodeScreenFrame,
  linkLine,
  noteLine,
  typedLastLine,
} from "../../../../src/remote/remoteScreen.ts";
import { terminalTheme } from "../../../../src/theme/terminalTheme.ts";
import { KriyonNative } from "../../modules/kriyon-native/index.ts";
import {
  Button,
  IconButton,
  KEY_TEXT_MAX,
  useLook,
  WaitingCover,
} from "../kit.tsx";
import { KEYS, typedLine } from "../state/keys.ts";
import { arrivalUnknown, toBase64, usePhone } from "../state/phone.ts";
import { wordsOf } from "../state/words.ts";
import { PAGE_SOURCE, Page, type PageHandle } from "../terminal/Page.tsx";
import { readPageMessage } from "../terminal/protocol.ts";
import { fonts, useDesktopTheme } from "../theme.ts";
import { Answers } from "./Answers.tsx";
import { EarlierOutput } from "./EarlierOutput.tsx";

/**
 * Scripts kept for a page still loading. Past this many, they are dropped
 * and the session opened again once the page is ready: a fresh screen says
 * everything the dropped frames would have.
 */
const MAX_WAITING = 256;

/** The page and the scripts waiting for it. */
interface PageScripts {
  /** Frames were dropped: ask for the session afresh once ready. */
  fresh: { current: boolean };
  page: { current: PageHandle | null };
  ready: { current: boolean };
  waiting: { current: string[] };
}

/** Run `script` in the page now, or once it says it is ready. */
function runIn(scripts: PageScripts, script: string): void {
  const { fresh, page, ready, waiting } = scripts;
  if (ready.current && page.current) {
    page.current.injectJavaScript(`${script};true;`);
    return;
  }
  if (waiting.current.length >= MAX_WAITING) {
    waiting.current = [];
    fresh.current = true;
  }
  waiting.current.push(script);
}

/**
 * The line above the screen while the link is up: a Viewer only watches; a
 * Controller hears who typed last when it wasn't this phone, a hint and
 * never a lock. Nothing to say otherwise.
 */
function roleLine(controller: boolean, typing: Typing | null): string | null {
  if (!controller) {
    return "This phone may only watch.";
  }
  return typing === "host" || typing === "other" ? typedLastLine(typing) : null;
}

/** Typed text as the bytes the terminal expects. */
const utf8 = new TextEncoder();

export function TerminalView({
  hostId,
  sessionId,
  shown = true,
}: {
  hostId: string;
  sessionId: string;
  /**
   * Whether it is the view showing. Hidden, its page stays loaded (made
   * again, it would load the whole terminal) but its screen is off.
   */
  shown?: boolean;
}) {
  const page = useRef<PageHandle>(null);
  const ready = useRef(false);
  const waiting = useRef<string[]>([]);
  const fresh = useRef(false);
  const loads = useRef(0);
  const [pageMade, makePageAgain] = useReducer((made: number) => made + 1, 0);
  const [note, setNote] = useState<string | null>(null);
  // Whether a screen has come yet: until then, it says it is getting one.
  const [seen, setSeen] = useState(false);
  const host = usePhone((state) => state.states[hostId]);
  const session = host?.sessions.find((one) => one.id === sessionId);
  const mayType = Boolean(session?.mayType);
  // Free typing is off while Claude asks: its choices answer it instead.
  const asking = mayAnswer(session);
  const typing = mayType && !asking;
  const connected = host?.link === "connected";
  const controller = host?.role === "controller";
  const { t, text } = useLook();
  const [line, setLine] = useState("");
  const [ctrl, setCtrl] = useState(false);
  const desktop = useDesktopTheme();
  const palette = JSON.stringify({
    ...terminalTheme(desktop),
    background: t.bg,
  });
  const fitting = usePhone((state) => state.terminalFit);
  // The theme's colours, and fit to width or not: sent again to a new page.
  const themeScript = `window.kriyon.theme(${JSON.stringify(palette)});window.kriyon.fit(${fitting})`;
  // The phone's own size, as the page measured it, and the one the computer
  // was last told: a Controller's size is the session's once it types
  // (ADR-0063). Told again for each new size, and after typing was off.
  const [size, setSize] = useState<{ cols: number; rows: number } | null>(null);
  const told = useRef<string | null>(null);
  // The computer takes a size only once it has sent the screen (and again
  // on each new link), so a size it refused is told again when a whole
  // screen comes: `screens` counts them, `sizeTurn` runs the telling again.
  const screens = useRef(0);
  const [sizeTurn, tellSizeAgain] = useReducer((turn: number) => turn + 1, 0);
  // The newest earlier output was asked for the rows above the screen:
  // once while shown, and again for a new page.
  const tailAsked = useRef(false);
  const cols = size?.cols;
  const rows = size?.rows;
  // How this phone's typing went means nothing once it may no longer type
  // (made a Viewer, the link down): the line under the screen goes.
  useEffect(() => {
    if (!mayType) {
      setNote(null);
    }
  }, [mayType]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `sizeTurn` is the re-run trigger (a whole screen came), not a value the body reads.
  useEffect(() => {
    if (!mayType) {
      told.current = null;
      return;
    }
    if (cols === undefined || rows === undefined) {
      return;
    }
    const said = `${cols}x${rows}`;
    if (told.current === said) {
      return;
    }
    told.current = said;
    const before = screens.current;
    KriyonNative.resize(hostId, sessionId, cols, rows).catch(() => {
      // Not taken (no screen yet, the link down): told again at the next
      // whole screen, or now if one came while this was refused.
      told.current = null;
      if (screens.current !== before) {
        tellSizeAgain();
      }
    });
  }, [cols, hostId, mayType, rows, sessionId, sizeTurn]);

  useEffect(() => {
    const frames = KriyonNative.addListener("onScreenFrame", (event) => {
      if (event.hostId === hostId && event.sessionId === sessionId) {
        setSeen(true);
        if (decodeScreenFrame(event.frame)?.kind === "screen") {
          screens.current += 1;
          tellSizeAgain();
        }
        runIn(
          { fresh, page, ready, waiting },
          `window.kriyon.frame("${toBase64(event.frame)}")`
        );
      }
    });
    return () => frames.remove();
  }, [hostId, sessionId]);

  useEffect(() => {
    if (!shown) {
      return;
    }
    // The session is open already (its screen's): this turns its screen on
    // while shown, off when hidden or gone.
    const { hideScreen, showScreen } = usePhone.getState();
    showScreen(hostId, sessionId, "terminal").catch((error: unknown) =>
      setNote(wordsOf(error))
    );
    return () => {
      tailAsked.current = false;
      hideScreen(hostId, sessionId, "terminal").catch(() => undefined);
      // Its earlier output goes with it: kept only while shown.
      usePhone.getState().closeEarlier();
    };
  }, [hostId, sessionId, shown]);

  // The page follows the theme, and fit to width.
  useEffect(() => {
    runIn({ fresh, page, ready, waiting }, themeScript);
  }, [themeScript]);

  /**
   * The field's line: with ctrl held, its control key; else typed, then
   * Enter after a beat, as the desktop sends a prompt.
   */
  const submit = () => {
    const text = line;
    setLine("");
    if (ctrl || !session?.mayCompose) {
      // A control key, or an answer to a question showing: typed keys.
      setCtrl(false);
      send(typedLine(text, ctrl));
      return;
    }
    // A message to Claude: the computer types it, then Enter.
    usePhone
      .getState()
      .sendMessage(hostId, sessionId, text)
      .catch((error: unknown) => {
        // Not sent (someone typing at the computer, say): the words come
        // back to send again, unless something new was typed meanwhile.
        // Not when the computer never answered: it may have reached Claude.
        if (!arrivalUnknown(error)) {
          setLine((now) => now || text);
        }
        setNote(wordsOf(error));
      });
  };

  /** Send `bytes` to the session, saying why if it can't go. */
  const send = (bytes: Uint8Array) => {
    if (bytes.length === 0) {
      return;
    }
    KriyonNative.input(hostId, sessionId, bytes).catch((error: unknown) =>
      setNote(wordsOf(error))
    );
  };

  /** Rows are free above the screen: fill them with earlier output. */
  const fillRoom = (rows: number) => {
    if (rows <= 0 || tailAsked.current) {
      return;
    }
    tailAsked.current = true;
    usePhone
      .getState()
      .earlierTail(hostId, sessionId)
      .then((bytes) => {
        if (bytes) {
          runIn(
            { fresh, page, ready, waiting },
            `window.kriyon.earlier("${bytes}")`
          );
        }
      });
  };

  /** The page loaded (again): send what waited, or the session afresh. */
  const pageReady = () => {
    loads.current += 1;
    ready.current = true;
    const queued = waiting.current.splice(0);
    if (loads.current > 1) {
      tailAsked.current = false;
    }
    if (loads.current > 1 || fresh.current) {
      // A new page, or frames dropped: ask for the whole screen again, on
      // the same open session.
      fresh.current = false;
      usePhone
        .getState()
        .showScreen(hostId, sessionId, "terminal")
        .catch((error: unknown) => setNote(wordsOf(error)));
      page.current?.injectJavaScript(`${themeScript};true;`);
      return;
    }
    for (const script of queued) {
      page.current?.injectJavaScript(`${script};true;`);
    }
  };

  const key = (label: string, bytes: string, accessibilityLabel: string) => (
    <Pressable
      accessibilityLabel={accessibilityLabel}
      accessibilityRole="button"
      key={label}
      onPress={() => send(utf8.encode(bytes))}
      style={({ pressed }) => ({
        alignItems: "center",
        backgroundColor: pressed ? t.lineStrong : t.overlay,
        borderColor: t.lineStrong,
        borderRadius: 8,
        borderWidth: 1,
        flex: 1,
        justifyContent: "center",
        minHeight: 44,
      })}
    >
      <Text
        maxFontSizeMultiplier={KEY_TEXT_MAX}
        numberOfLines={1}
        style={{ color: t.ink1, fontFamily: fonts.mono, fontSize: 13 }}
      >
        {label}
      </Text>
    </Pressable>
  );

  return (
    <View style={{ flex: 1 }}>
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
        <Text
          style={[
            text.caption,
            { color: connected ? t.ink2 : t.amberInk, flex: 1 },
          ]}
        >
          {connected
            ? roleLine(controller, session?.typing ?? null)
            : linkLine(host?.link ?? "connecting")}
        </Text>
        {connected ? (
          <Button
            kind="ghost"
            label="Earlier output"
            onPress={() => {
              usePhone.getState().showEarlier(hostId, sessionId);
            }}
          />
        ) : null}
      </View>
      <View
        style={{
          backgroundColor: t.bg,
          flex: 1,
          opacity: connected ? 1 : 0.5,
          paddingHorizontal: 10,
        }}
      >
        <Page
          accessibilityLabel="Terminal screen"
          hideKeyboardAccessoryView
          // Made again under a new key: see onRenderProcessGone.
          key={pageMade}
          onContentProcessDidTerminate={() => {
            // iOS ended the page's process: load it again.
            ready.current = false;
            page.current?.reload();
          }}
          onLoadStart={() => {
            ready.current = false;
          }}
          onMessage={(event) => {
            const message = readPageMessage(event.nativeEvent.data);
            if (message?.type === "ready") {
              pageReady();
            } else if (message?.type === "note") {
              setNote(noteLine(message.note));
            } else if (message?.type === "room") {
              fillRoom(message.rows);
            } else if (message?.type === "size") {
              setSize({ cols: message.cols, rows: message.rows });
            }
          }}
          onRenderProcessGone={() => {
            // Android ended the page's process. Its web view can't be used
            // again (reload does nothing): make a new one, which says
            // "ready" and gets the screen afresh.
            ready.current = false;
            makePageAgain();
          }}
          ref={page}
          source={PAGE_SOURCE}
          style={{ backgroundColor: t.bg }}
          // The terminal's grid is measured in its own font: Android's
          // text zoom (the phone's text size) would overlap its rows.
          textZoom={100}
        />
        <WaitingCover done={seen} label="Getting the screen" />
      </View>
      {note ? (
        <Text
          style={[text.caption, { paddingHorizontal: 16, paddingVertical: 6 }]}
        >
          {note}
        </Text>
      ) : null}
      {asking ? (
        <View
          style={{
            backgroundColor: t.card,
            borderTopColor: t.line,
            borderTopWidth: 1,
            gap: 10,
            padding: 12,
          }}
        >
          <Text style={text.body}>{askLine(session?.question?.text)}</Text>
          <Answers
            hostId={hostId}
            onAnswered={({ line }) => setNote(line)}
            question={session?.question}
            screenOn
            sessionId={sessionId}
          />
        </View>
      ) : null}
      {typing ? (
        <>
          <View
            accessibilityLabel="Keys"
            accessibilityRole="toolbar"
            style={{
              backgroundColor: t.card,
              borderTopColor: t.line,
              borderTopWidth: 1,
              flexDirection: "row",
              gap: 6,
              padding: 8,
            }}
          >
            {KEYS.slice(0, 2).map((k) =>
              key(k.label, k.bytes, k.accessibilityLabel)
            )}
            <Pressable
              accessibilityLabel="Control"
              accessibilityRole="switch"
              accessibilityState={{ checked: ctrl }}
              onPress={() => setCtrl((held) => !held)}
              style={{
                alignItems: "center",
                backgroundColor: ctrl ? t.accentSoft : t.overlay,
                borderColor: ctrl ? t.accentLine : t.lineStrong,
                borderRadius: 8,
                borderWidth: 1,
                flex: 1,
                justifyContent: "center",
                minHeight: 44,
              }}
            >
              <Text
                maxFontSizeMultiplier={KEY_TEXT_MAX}
                numberOfLines={1}
                style={{
                  color: ctrl ? t.accentInk : t.ink1,
                  fontFamily: fonts.mono,
                  fontSize: 13,
                }}
              >
                ctrl
              </Text>
            </Pressable>
            {KEYS.slice(2).map((k) =>
              key(k.label, k.bytes, k.accessibilityLabel)
            )}
          </View>
          <View
            style={{
              alignItems: "center",
              backgroundColor: t.rail,
              borderTopColor: t.overlay,
              borderTopWidth: 1,
              flexDirection: "row",
              gap: 8,
              paddingHorizontal: 12,
              paddingVertical: 10,
            }}
          >
            <TextInput
              accessibilityLabel="Type into the terminal"
              autoCapitalize="none"
              autoCorrect={false}
              onChangeText={setLine}
              onSubmitEditing={submit}
              placeholder={ctrl ? "A letter for ctrl-…" : "Type, then Enter"}
              placeholderTextColor={t.muted}
              returnKeyType="send"
              style={{
                backgroundColor: t.card,
                borderColor: t.accentLine,
                borderRadius: 22,
                borderWidth: 1,
                color: t.ink,
                flex: 1,
                fontFamily: fonts.mono,
                fontSize: 15,
                minHeight: 44,
                minWidth: 0,
                paddingHorizontal: 14,
              }}
              submitBehavior="submit"
              value={line}
            />
            <IconButton
              color={t.onAccent}
              icon="enter"
              label="Enter"
              onPress={submit}
              tint={t.accent}
            />
          </View>
        </>
      ) : null}
      <EarlierOutput hostId={hostId} sessionId={sessionId} />
    </View>
  );
}
