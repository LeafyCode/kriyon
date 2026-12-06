import {
  authenticateAsync,
  getEnrolledLevelAsync,
  SecurityLevel,
} from "expo-local-authentication";
import { create } from "zustand";
import {
  type HostSummary,
  pairingCodeFrom,
} from "../../../../src/remote/hostSummary.ts";
import type { ReadableSummary } from "../../../../src/remote/readableSummary.ts";
import {
  type EntriesChangedEvent,
  type FolderListing,
  KriyonNative,
  type PairedHost,
} from "../../modules/kriyon-native/index.ts";
import {
  type AppLock,
  type LockEvent,
  type LockState,
  lockIsOn,
  nextLock,
  readAppLock,
  unlockWords,
} from "./lock.ts";
import { type PushStatus, registerPush } from "./push.ts";
import { wordsOf } from "./words.ts";

/** Which screen shows. */
export type Screen =
  | { kind: "home" }
  | { kind: "computers" }
  | { kind: "pair" }
  | { kind: "settings" }
  | { hostId: string; kind: "new" }
  | {
      hostId: string;
      kind: "session";
      sessionId: string;
      /** Which view opens first; Readable unless said. */
      view?: "readable" | "terminal";
    };

/** Where a pairing started here stands. */
export type Pairing =
  | { phase: "idle" }
  | { phase: "working" }
  | {
      code: string;
      /** When the code stops working (Unix ms), if the computer said. */
      expiresAtMs?: number | null;
      phase: "code";
      /** Asked through the relay account, with no QR code (ADR-0067). */
      byAccount?: boolean;
      /** The role the computer offers this phone, if it said. */
      role?: "viewer" | "controller" | null;
    }
  | { name: string; phase: "paired" }
  | { phase: "failed"; reason: string };

/**
 * The code step as Rust gives it (`{code, role, expiresAtMs}`, as JSON):
 * anything it doesn't say, or says oddly, is left unknown. Text that isn't
 * JSON is taken as the code itself.
 */
export function codeStep(offer: string): Extract<Pairing, { phase: "code" }> {
  let read: unknown;
  try {
    read = JSON.parse(offer);
  } catch {
    return { code: offer, expiresAtMs: null, phase: "code", role: null };
  }
  const fields = (read ?? {}) as Record<string, unknown>;
  const { code, expiresAtMs, role } = fields;
  return {
    code: typeof code === "string" ? code : offer,
    expiresAtMs: typeof expiresAtMs === "number" ? expiresAtMs : null,
    phase: "code",
    role: role === "viewer" || role === "controller" ? role : null,
  };
}

/**
 * The folder picker over New session ([Folder browsing], ADR-0068): the
 * folders gone into on one computer, home first, and the last one's
 * listing once it came.
 */
export interface FolderBrowse {
  /** A project is being added. */
  adding: boolean;
  /** Why the last listing or add didn't happen, in the computer's words. */
  error: string | null;
  hostId: string;
  listing: FolderListing | null;
  loading: boolean;
  /** The paths gone into, home first; the last is the one listed. */
  trail: string[];
}

/**
 * The path of folder `name` inside `path`, spelled with the separator the
 * computer spells `path` with (a Windows computer's backslash).
 */
export function childPath(path: string, name: string): string {
  const separator = path.includes("\\") && !path.includes("/") ? "\\" : "/";
  return path.endsWith(separator)
    ? `${path}${name}`
    : `${path}${separator}${name}`;
}

const SEPARATOR = /[\\/]/;

/** A folder's own name: the last part of its path, in either separator. */
export function folderName(path: string): string {
  const parts = path.split(SEPARATOR).filter(Boolean);
  return parts.at(-1) ?? path;
}

/** Whether `error` is a native call's rejection with `code`. */
function hasCode(error: unknown, code: string): boolean {
  return (
    typeof error === "object" &&
    error !== null &&
    (error as { code?: unknown }).code === code
  );
}

/** How the person wants a session shown here: its screen, its entries. */
interface View {
  entries: boolean;
  screen: boolean;
}

interface PhoneStore {
  /**
   * Add the folder shown in the picker as a project, or first make the one
   * folder `newFolder` inside it; then New session shows with it chosen.
   */
  addFolderProject: (newFolder: string | null) => Promise<void>;
  /** Why alerts couldn't be turned on or off, if they couldn't. */
  alertsError: string | null;
  /** Whether this phone's alerts are on, as the person left them. */
  alertsOn: boolean;
  /** The app lock as the person set it (Rust keeps it). */
  appLock: AppLock;
  /**
   * The phone's Back (Android's gesture or button, and the screens' own):
   * home from any screen, cancelling a pairing on the way. `false` at home,
   * so Android leaves the app.
   */
  back: () => boolean;
  /** Open the folder picker on `hostId` at its home folder. */
  browseFolders: (hostId: string) => Promise<void>;
  cancelPairing: () => Promise<void>;
  /** Close the earlier output; one still coming is dropped. */
  closeEarlier: () => void;
  /**
   * Close a session's readable view (and its stream): its entries go; why
   * it had none stays, so the terminal keeps saying it.
   */
  closeReadable: (hostId: string, sessionId: string) => Promise<void>;
  /** The phone has no passcode to ask for: go on without the lock. */
  continueUnlocked: () => void;
  deviceId: string | null;
  /**
   * When dialing each computer began without an answer (Unix ms), while it
   * still hasn't: how long its card has said "Connecting…".
   */
  dialingSince: Record<string, number>;
  /**
   * A session's earlier output while it shows: what scrolled past in its
   * terminal (raw bytes as base64, drawn `cols` wide), or why it didn't
   * come. Both `null` while it is coming. Kept only while shown.
   */
  earlier: EarlierOutput | null;
  /**
   * The newest part of a session's earlier output, raw bytes as base64, for
   * the rows free above its screen; `null` when there is none or it didn't
   * come (those rows stay empty: nothing to say).
   */
  earlierTail: (hostId: string, sessionId: string) => Promise<string | null>;
  /** A session's readable view changed in Rust: kept whole while it is read. */
  entriesChanged: (event: EntriesChangedEvent) => void;
  /** The folder picker, while it shows. */
  folders: FolderBrowse | null;
  /** Up one folder; from the home folder, close the picker. */
  folderUp: () => Promise<void>;
  forget: (hostId: string) => Promise<void>;
  /** Forget a session's readable view (the person left the session). */
  forgetReadable: (hostId: string, sessionId: string) => void;
  /** Give back typing control of a session: the computer holds it again. */
  giveBack: (hostId: string, sessionId: string) => Promise<void>;
  /** Turn an open session's screen off, after what was asked before it. */
  hideScreen: (hostId: string, sessionId: string) => Promise<void>;
  hostChanged: (state: HostSummary) => void;
  hosts: PairedHost[];
  /** The sessions an older page was asked for and hasn't come, by
   *  [`readableKey`]. */
  loadingOlder: Record<string, true>;
  /**
   * Ask the computer for the page of a session's readable view before what
   * it shows. Never rejects: an ask that fails is made again at the next
   * scroll.
   */
  loadOlder: (hostId: string, sessionId: string) => Promise<void>;
  /** Locked or open, and since when the app was away. */
  lock: LockState;
  /** The app started, went away, came back, or was unlocked. */
  lockEvent: (event: LockEvent) => void;
  /** Why the lock didn't open: the phone has no passcode, or its words. */
  lockProblem: "noPasscode" | string | null;
  /** The desktop theme the person picked for the phone (Rust keeps it);
   *  `null` matches the phone's light or dark. */
  look: string | null;
  /**
   * Start a session in `projectId` on `hostId`, titled `title` or after the
   * project; once it starts, its screen shows.
   */
  newSession: (
    hostId: string,
    projectId: string,
    title: string | null
  ) => Promise<void>;
  /** Why the last new session didn't start, in the computer's words. */
  newSessionError: string | null;
  /** The project New session shows chosen (one just added), if any. */
  newSessionProject: string | null;
  /** A new session is being started. */
  newSessionStarting: boolean;
  /** Computers too old to browse folders: New session offers no picker. */
  noFolderPicker: Record<string, true>;
  /** Go into folder `name` of the one the picker shows. */
  openFolder: (name: string) => Promise<void>;
  /**
   * Open a session's stream, then read it as readable-view entries (or,
   * with `entries` false, not yet: the terminal shows first). Rejects when
   * the session can't be opened; a read that fails is shown as no entries,
   * with why.
   */
  openReadable: (
    hostId: string,
    sessionId: string,
    entries?: boolean
  ) => Promise<void>;
  pair: (inviteText: string) => Promise<void>;
  /**
   * Pair with a computer on this phone's relay account, no QR code
   * (ADR-0067): the code shows on the pairing screen, as for a QR code.
   */
  pairByAccount: (hostId: string) => Promise<void>;
  pairing: Pairing;
  /** Where phone alerts stand; `null` until asked. */
  push: PushStatus | null;
  /**
   * Each session's readable view as Rust last sent it, by [`readableKey`];
   * none until its first entries come. `unavailable` words mean show the
   * terminal; they stay until the person tries again or leaves the session.
   */
  readable: Record<string, ReadableSummary>;
  /**
   * Read an open session's entries only while its readable view shows: off
   * behind the terminal, so nothing crosses the link for a view not seen;
   * back on, the computer sends only what changed meanwhile.
   */
  readEntries: (hostId: string, sessionId: string, on: boolean) => void;
  /** The sessions being read now, by [`readableKey`]. */
  reading: Record<string, true>;
  /** Dial every computer not linked now, at once: pull down on Home. */
  refresh: () => void;
  /** Read a session's entries again, after it had none. */
  retryReadable: (hostId: string, sessionId: string) => void;
  screen: Screen;
  /**
   * Send `text` to Claude in a session this phone controls, as the
   * desktop's composer does: the computer types it, then Enter. Rejects with
   * the computer's words when it refuses (a question showing).
   */
  sendMessage: (
    hostId: string,
    sessionId: string,
    text: string
  ) => Promise<void>;
  /** Turn this phone's alerts on or off; Rust keeps it for the next start. */
  setAlerts: (on: boolean) => Promise<void>;
  /** Change the app lock (on, off, or its time); kept, and used at once. */
  setAppLock: (change: Partial<AppLock>) => Promise<void>;
  /** Keeps the phone's theme; `null` to match the phone. */
  setLook: (id: string | null) => Promise<void>;
  setTerminalFit: (on: boolean) => void;
  show: (screen: Screen) => void;
  /**
   * Show a session's earlier output, asked of the computer now: its newest
   * part, which comes quickly even through a slow relay, or `all` of it
   * (what was shown stays until all of it comes).
   */
  showEarlier: (
    hostId: string,
    sessionId: string,
    all?: boolean
  ) => Promise<void>;
  /** Turn an open session's screen on, after what was asked before it. */
  showScreen: (hostId: string, sessionId: string) => Promise<void>;
  start: (deviceName: string) => Promise<void>;
  startError: string | null;
  states: Record<string, HostSummary>;
  /** Whether a session's terminal shrinks to fit the phone's width. */
  terminalFit: boolean;
  /** Ask the phone (Face ID, Touch ID, fingerprint or passcode) to unlock. */
  unlock: () => Promise<void>;
  /** Each session's view as last asked of Rust, by `readableKey`. */
  views: Record<string, View>;
}

/** A session's earlier output, as `earlier` holds it. */
export interface EarlierOutput {
  /** The raw output as base64; `""` when the computer had none. */
  bytes: string | null;
  cols: number | null;
  error: string | null;
  /** All of it was asked for and is coming; what shows stays meanwhile. */
  gettingAll: boolean;
  hostId: string;
  /** Bytes of older output the computer kept and didn't send; 0: all. */
  older: number;
  sessionId: string;
}

/** What the newest part of the earlier output leaves out, in words. */
export function olderWords(older: number): string {
  const mb = older / 1_000_000;
  const size =
    mb >= 1
      ? `${mb.toFixed(1)} MB`
      : `${Math.max(1, Math.round(older / 1000))} KB`;
  return `The newest part. ${size} older is on the computer.`;
}

/** A session's key in `readable`. */
export function readableKey(hostId: string, sessionId: string): string {
  return `${hostId}/${sessionId}`;
}

/** `readable` without `key`. */
function without<T>(record: Record<string, T>, key: string): Record<string, T> {
  const { [key]: _gone, ...rest } = record;
  return rest;
}

/**
 * The last view's number. Rust takes only a view newer than the last it
 * took, so calls may reach it in any order: nothing here waits on another.
 * Numbered from the clock (in microseconds), so the app's JavaScript loaded
 * again starts above every view it asked before: Rust outlives it.
 */
let viewSeq = 0;

function nextSeq(): number {
  viewSeq = Math.max(viewSeq + 1, Date.now() * 1000);
  return viewSeq;
}

/**
 * Ask Rust to show a session as `view` (`null`: closed). Rust keeps it
 * across links; it fails only for a computer not paired here.
 */
function setView(
  hostId: string,
  sessionId: string,
  view: View | null,
  screen: "fresh" | "kept" | "off" = "off"
): Promise<void> {
  const key = readableKey(hostId, sessionId);
  usePhone.setState((state) => ({
    views: view ? { ...state.views, [key]: view } : without(state.views, key),
  }));
  return KriyonNative.setView(
    hostId,
    sessionId,
    nextSeq(),
    view !== null,
    view?.screen ? screen : "off",
    view?.entries ?? false
  );
}

/** Change part of a session's view; the rest stays as last asked. */
function changeView(
  hostId: string,
  sessionId: string,
  change: Partial<View>
): Promise<void> {
  const now = usePhone.getState().views[readableKey(hostId, sessionId)] ?? {
    entries: false,
    screen: false,
  };
  // A screen shown asks for a fresh one; with one on, a change to
  // something else keeps it as it is.
  return setView(
    hostId,
    sessionId,
    { ...now, ...change },
    change.screen ? "fresh" : "kept"
  );
}

/**
 * The phone app's copy of what Rust reports: this phone's id, its paired
 * computers and each one's latest state, the pairing in progress, and which
 * screen shows. Rust keeps the computers and decides; this keeps what it
 * said.
 */
export const usePhone = create<PhoneStore>((set, get) => ({
  back: () => {
    const { cancelPairing, folderUp, folders, screen, show } = get();
    if (screen.kind === "home") {
      return false;
    }
    if (screen.kind === "new" && folders) {
      folderUp().catch(() => undefined);
      return true;
    }
    if (screen.kind === "pair") {
      cancelPairing().catch(() => undefined);
    }
    show({ kind: "home" });
    return true;
  },
  cancelPairing: async () => {
    set({ pairing: { phase: "idle" } });
    await KriyonNative.cancelPairing().catch(() => undefined);
  },
  closeReadable: (hostId, sessionId) => {
    const key = readableKey(hostId, sessionId);
    set((state) => ({
      readable: state.readable[key]?.unavailable
        ? state.readable
        : without(state.readable, key),
      reading: without(state.reading, key),
    }));
    // Closing the stream stops its entries too.
    return setView(hostId, sessionId, null);
  },
  closeEarlier: () => set({ earlier: null }),
  earlierTail: (hostId, sessionId) =>
    KriyonNative.earlierOutput(hostId, sessionId, false).then(
      (json) => (JSON.parse(json) as { bytes: string }).bytes || null,
      () => null
    ),
  // The session stays open while its screen goes off (reading again).
  hideScreen: (hostId, sessionId) =>
    changeView(hostId, sessionId, { screen: false }),
  deviceId: null,
  earlier: null,
  entriesChanged: ({ hostId, sessionId, summary }) =>
    set((state) => {
      const key = readableKey(hostId, sessionId);
      // Late news from a read that was closed changes nothing.
      return state.reading[key]
        ? {
            // Whatever came, the page asked is in it or no longer coming.
            loadingOlder: without(state.loadingOlder, key),
            readable: { ...state.readable, [key]: summary },
          }
        : {};
    }),
  forget: async (hostId) => {
    await KriyonNative.forget(hostId);
    set((state) => {
      const { [hostId]: _gone, ...states } = state.states;
      const { [hostId]: _wait, ...dialingSince } = state.dialingSince;
      const showing =
        state.screen.kind === "session" && state.screen.hostId === hostId;
      return {
        dialingSince,
        hosts: state.hosts.filter((one) => one.hostId !== hostId),
        screen: showing ? { kind: "home" } : state.screen,
        states,
        // Its sessions' views go with it: nothing is shown from there now.
        views: Object.fromEntries(
          Object.entries(state.views).filter(
            ([key]) => !key.startsWith(readableKey(hostId, ""))
          )
        ),
      };
    });
  },
  hostChanged: (hostState) => {
    set((state) => {
      const { [hostState.hostId]: since, ...others } = state.dialingSince;
      const dialing = hostState.link === "connecting";
      return {
        dialingSince: dialing
          ? { ...others, [hostState.hostId]: since ?? Date.now() }
          : others,
        states: { ...state.states, [hostState.hostId]: hostState },
      };
    });
    // A computer made this phone a Controller: the lock is on from now,
    // kept, so the next start locks before the role is heard again.
    const { appLock, setAppLock } = get();
    if (hostState.role === "controller" && appLock.on === null) {
      setAppLock({ on: true }).catch(() => undefined);
    }
  },
  hosts: [],
  folders: null,
  noFolderPicker: {},
  newSessionProject: null,
  browseFolders: (hostId) => {
    set({
      folders: {
        adding: false,
        error: null,
        hostId,
        listing: null,
        loading: false,
        trail: [],
      },
    });
    return listFolders(hostId, null, []);
  },
  openFolder: (name) => {
    const { folders } = get();
    if (!folders?.listing || folders.loading) {
      return Promise.resolve();
    }
    return listFolders(
      folders.hostId,
      childPath(folders.listing.path, name),
      folders.trail
    );
  },
  folderUp: () => {
    const { folders } = get();
    if (!folders) {
      return Promise.resolve();
    }
    const trail = folders.trail.slice(0, -1);
    const up = trail.at(-1);
    if (up === undefined) {
      set({ folders: null });
      return Promise.resolve();
    }
    return listFolders(folders.hostId, up, trail.slice(0, -1));
  },
  addFolderProject: async (newFolder) => {
    const { folders } = get();
    if (!folders?.listing || folders.adding) {
      return;
    }
    const { hostId } = folders;
    changeFolders(hostId, { adding: true, error: null });
    try {
      const projectId = await KriyonNative.addProject(
        hostId,
        folders.listing.path,
        newFolder?.trim() || null
      );
      if (get().folders?.hostId === hostId) {
        set({ folders: null, newSessionProject: projectId });
      }
    } catch (error) {
      changeFolders(hostId, { adding: false, error: wordsOf(error) });
    }
  },
  newSession: async (hostId, projectId, title) => {
    // One start at a time: a second tap would start a second session.
    if (get().newSessionStarting) {
      return;
    }
    set({ newSessionError: null, newSessionStarting: true });
    try {
      // A blank title is Rust's to name after the project.
      const sessionId = await KriyonNative.startSession(
        hostId,
        projectId,
        title || null
      );
      // Only if the person is still waiting for it here.
      const { screen } = get();
      if (screen.kind === "new" && screen.hostId === hostId) {
        set({ screen: { hostId, kind: "session", sessionId } });
      }
    } catch (error) {
      set({ newSessionError: wordsOf(error) });
    } finally {
      set({ newSessionStarting: false });
    }
  },
  newSessionError: null,
  newSessionStarting: false,
  forgetReadable: (hostId, sessionId) =>
    set((state) => ({
      readable: without(state.readable, readableKey(hostId, sessionId)),
    })),
  openReadable: (hostId, sessionId, entries = true) => {
    const key = readableKey(hostId, sessionId);
    set((state) => ({ reading: { ...state.reading, [key]: true } }));
    return changeView(hostId, sessionId, { entries }).catch(
      (error: unknown) => {
        set((state) => ({ reading: without(state.reading, key) }));
        throw error;
      }
    );
  },
  // On the session open (openReadable): a fresh screen each time.
  showScreen: (hostId, sessionId) =>
    changeView(hostId, sessionId, { screen: true }),
  pair: async (inviteText) => {
    if (inviteText.trim() === "") {
      set({
        pairing: {
          phase: "failed",
          reason: "Paste the pairing code from the computer first.",
        },
      });
      return;
    }
    // Scanned or pasted, the same check; Rust reads the rest of it.
    const text = pairingCodeFrom(inviteText);
    if (!text) {
      set({
        pairing: {
          phase: "failed",
          reason: "That isn't a Kriyon pairing code.",
        },
      });
      return;
    }
    set({ pairing: { phase: "working" } });
    try {
      set({ pairing: codeStep(await KriyonNative.pair(text)) });
      const host = await KriyonNative.finishPairing();
      set({
        hosts: await KriyonNative.hosts(),
        pairing: { name: host.name, phase: "paired" },
      });
    } catch (error) {
      set({ pairing: { phase: "failed", reason: wordsOf(error) } });
    }
  },
  pairByAccount: async (hostId) => {
    set({ pairing: { phase: "working" }, screen: { kind: "pair" } });
    try {
      set({
        pairing: {
          ...codeStep(await KriyonNative.pairByAccount(hostId)),
          byAccount: true,
        },
      });
      const host = await KriyonNative.finishPairing();
      set({
        hosts: await KriyonNative.hosts(),
        pairing: { name: host.name, phase: "paired" },
      });
    } catch (error) {
      set({ pairing: { phase: "failed", reason: wordsOf(error) } });
    }
  },
  pairing: { phase: "idle" },
  push: null,
  readable: {},
  reading: {},
  readEntries: (hostId, sessionId, on) => {
    const view = get().views[readableKey(hostId, sessionId)];
    // Only an open session's, and only a change.
    if (view && view.entries !== on) {
      changeView(hostId, sessionId, { entries: on }).catch(() => undefined);
    }
  },
  retryReadable: (hostId, sessionId) => {
    const key = readableKey(hostId, sessionId);
    if (!get().readable[key]?.unavailable) {
      return;
    }
    set((state) => ({ readable: without(state.readable, key) }));
    // The session stays open: its entries off, then on, are read afresh.
    changeView(hostId, sessionId, { entries: false }).catch(() => undefined);
    changeView(hostId, sessionId, { entries: true }).catch(() => undefined);
  },
  screen: { kind: "home" },
  views: {},
  sendMessage: (hostId, sessionId, text) =>
    KriyonNative.compose(hostId, sessionId, text),

  refresh: () => {
    try {
      KriyonNative.wake();
    } catch {
      // Not started yet: nothing to dial.
    }
  },

  show: (screen) =>
    set({
      folders: null,
      newSessionError: null,
      newSessionProject: null,
      screen,
    }),
  start: async (deviceName) => {
    try {
      const deviceId = await KriyonNative.start(deviceName);
      const appLock = readAppLock(KriyonNative.appLock());
      set({ appLock, look: KriyonNative.look() || null });
      get().lockEvent({ kind: "start" });
      KriyonNative.setPrivateInSwitcher(lockRule().on).catch(() => undefined);
      const hosts = await KriyonNative.hosts();
      set((state) => ({
        alertsOn: KriyonNative.alertsOn(),
        deviceId,
        // Rust says a computer's state when it changes: one still being
        // dialed (the app reloaded) may say nothing, so the wait counts
        // from now.
        dialingSince: {
          ...Object.fromEntries(
            hosts
              .filter((one) => !state.states[one.hostId])
              .map((one) => [one.hostId, Date.now()])
          ),
          ...state.dialingSince,
        },
        hosts,
        startError: null,
      }));
      // Alerts come once Rust is up: it seals the token for each computer.
      set({ push: await registerPush() });
    } catch (error) {
      set({ startError: wordsOf(error) });
    }
  },
  startError: null,
  dialingSince: {},
  states: {},
  alertsOn: true,
  alertsError: null,
  setAlerts: async (on) => {
    try {
      await KriyonNative.setAlerts(on);
      set({ alertsError: null, alertsOn: on });
    } catch (error) {
      set({ alertsError: wordsOf(error) });
    }
  },
  giveBack: (hostId, sessionId) => KriyonNative.giveBack(hostId, sessionId),
  showEarlier: async (hostId, sessionId, all = false) => {
    const shown = usePhone.getState().earlier;
    const keep =
      all &&
      shown?.hostId === hostId &&
      shown.sessionId === sessionId &&
      shown.bytes !== null;
    const asking: EarlierOutput = keep
      ? { ...shown, error: null, gettingAll: true }
      : {
          bytes: null,
          cols: null,
          error: null,
          gettingAll: false,
          hostId,
          older: 0,
          sessionId,
        };
    set({ earlier: asking });
    const came = await KriyonNative.earlierOutput(hostId, sessionId, all).then(
      (json) => {
        const { bytes, cols, older } = JSON.parse(json) as {
          bytes: string;
          cols: number;
          older?: number;
        };
        return { ...asking, bytes, cols, gettingAll: false, older: older ?? 0 };
      },
      (error: unknown) => ({
        ...asking,
        error: wordsOf(error),
        gettingAll: false,
      })
    );
    // Closed meanwhile, or asked again: this answer is no longer shown.
    if (usePhone.getState().earlier === asking) {
      set({ earlier: came });
    }
  },
  loadOlder: async (hostId, sessionId) => {
    // Marked first: the page may come before the ask returns.
    const key = readableKey(hostId, sessionId);
    set((state) => ({ loadingOlder: { ...state.loadingOlder, [key]: true } }));
    const asked = await KriyonNative.loadOlder(hostId, sessionId).catch(
      () => false
    );
    if (!asked) {
      set((state) => ({ loadingOlder: without(state.loadingOlder, key) }));
    }
  },
  loadingOlder: {},
  appLock: { afterS: 300, on: null },
  terminalFit: true,
  setTerminalFit: (on) => set({ terminalFit: on }),
  look: null,
  setLook: async (id) => {
    set({ look: id });
    await KriyonNative.setLook(id ?? "");
  },
  setAppLock: async (change) => {
    const appLock = { ...get().appLock, ...change };
    set({ appLock });
    await Promise.all([
      KriyonNative.setAppLock(appLock.on, appLock.afterS),
      KriyonNative.setPrivateInSwitcher(lockRule().on),
    ]);
  },
  lock: { awayAtMs: null, locked: false },
  lockEvent: (event) =>
    set((state) => ({ lock: nextLock(state.lock, event, lockRule()) })),
  lockProblem: null,
  unlock: async () => {
    // One ask at a time: a second (the button, while the ask made on
    // opening still shows) would cancel the first with "app_cancel".
    if (unlocking) {
      return;
    }
    unlocking = true;
    set({ lockProblem: null });
    try {
      const level = await getEnrolledLevelAsync();
      if (level === SecurityLevel.NONE) {
        set({ lockProblem: "noPasscode" });
        return;
      }
      // Face ID, Touch ID or the fingerprint, and the passcode after them.
      const result = await authenticateAsync({
        cancelLabel: "Cancel",
        disableDeviceFallback: false,
        promptMessage: "Unlock Kriyon",
      });
      if (result.success) {
        get().lockEvent({ kind: "unlocked" });
      } else {
        set({ lockProblem: unlockWords(result.error) });
      }
    } catch {
      set({ lockProblem: unlockWords("unknown") });
    } finally {
      unlocking = false;
    }
  },
  continueUnlocked: () => {
    set({ lockProblem: null });
    get().lockEvent({ kind: "unlocked" });
  },
}));

/** Whether the phone is asking to unlock now. */
let unlocking = false;

/** Change the picker on `hostId`, if it still shows there. */
function changeFolders(hostId: string, change: Partial<FolderBrowse>): void {
  usePhone.setState((state) =>
    state.folders?.hostId === hostId
      ? { folders: { ...state.folders, ...change } }
      : {}
  );
}

/**
 * List `path` (home for null) on `hostId` into the picker, after the
 * folders in `before`. A refusal keeps the folder shown and says why; a
 * computer too old to browse closes the picker for good.
 */
async function listFolders(
  hostId: string,
  path: string | null,
  before: string[]
): Promise<void> {
  changeFolders(hostId, { error: null, loading: true });
  try {
    const listing = JSON.parse(
      await KriyonNative.listFolders(hostId, path)
    ) as FolderListing;
    changeFolders(hostId, {
      listing,
      loading: false,
      trail: [...before, listing.path],
    });
  } catch (error) {
    if (hasCode(error, "Unsupported")) {
      usePhone.setState((state) => ({
        folders: null,
        noFolderPicker: { ...state.noFolderPicker, [hostId]: true },
      }));
      return;
    }
    changeFolders(hostId, { error: wordsOf(error), loading: false });
  }
}

/** The lock as it applies now: on or off, and the time away that locks it. */
function lockRule(): { afterS: number; on: boolean } {
  const { appLock, states } = usePhone.getState();
  const controller = Object.values(states).some(
    (summary) => summary.role === "controller"
  );
  return { afterS: appLock.afterS, on: lockIsOn(appLock, controller) };
}

/**
 * Bytes as base64, for the terminal page: a script can carry only text.
 * Built in chunks, so a big screen never overflows the call stack.
 */
export function toBase64(bytes: Uint8Array): string {
  const CHUNK = 0x80_00;
  let text = "";
  for (let at = 0; at < bytes.length; at += CHUNK) {
    text += String.fromCharCode(...bytes.subarray(at, at + CHUNK));
  }
  return btoa(text);
}
