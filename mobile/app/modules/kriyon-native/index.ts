/**
 * Kriyon's Rust library for the phone (crates/kriyon-mobile), through the
 * native module `KriyonNative`. Types mirror the Rust records field for
 * field; the module adds nothing of its own.
 */
import { type EventSubscription, requireNativeModule } from "expo";
import type { HostSummary } from "../../../../src/remote/hostSummary.ts";
import type { ReadableSummary } from "../../../../src/remote/readableSummary.ts";

/** A paired computer as kept (Rust `PairedHost`). */
export interface PairedHost {
  addrs: string[];
  hostId: string;
  name: string;
  pairedAtMs: number;
  relayUrl: string | null;
}

/** How a sign-in through a paired computer ended (Rust `SharedSignIn`). */
export type SharedSignIn =
  | "signedIn"
  | "declined"
  | "computerSignedOut"
  | "useBrowser";

/** A relay sign-in in progress (Rust `RelaySignIn`). */
export interface RelaySignIn {
  userCode: string;
  verificationUri: string;
  verificationUriComplete: string;
}

/** Our relay as the phone shows it (Rust `PhoneRelay`). */
export interface PhoneRelay {
  /** Whether this build has a relay at all; none: it is hidden. */
  available: boolean;
  on: boolean;
  passExpiresAt: number | null;
  /** What went wrong last, in the relay contract's words. */
  problem: string | null;
  signedIn: boolean;
  signIn: RelaySignIn | null;
}

/** The relay account, status only (Rust `RelayAccount`). */
export interface RelayAccount {
  blocked: boolean;
  deviceLimit: number;
  devices: {
    deviceId: string;
    /** Its endpoint id (64 hex). */
    deviceKey: string;
    name: string;
    platform: string;
    thisPhone: boolean;
  }[];
  paidUntil: string | null;
  /** `pending | active | past_due | canceled | expired`; null: never subscribed. */
  state: string | null;
}

/** One frame of an open session's screen, as the desktop reads them. */
export interface ScreenFrameEvent {
  frame: Uint8Array;
  hostId: string;
  sessionId: string;
}

/** An open session's readable view, whole, each time it changes. */
export interface EntriesChangedEvent {
  hostId: string;
  sessionId: string;
  summary: ReadableSummary;
}

/**
 * A Rust refusal's kind, the `code` of the error a call rejects with
 * (Rust `MobileError`), plus the module's own two.
 */
export type KriyonErrorCode =
  | "Store"
  | "Invalid"
  | "NotConnected"
  | "NotOpen"
  | "NoControl"
  | "NoScreen"
  | "Link"
  | "Refused"
  | "Unsupported"
  | "NotStarted"
  | "NoPairing";

/** One folder in a computer's listing (Rust `FolderInfo`). */
export interface FolderEntry {
  /** A git repository's top. */
  isGit: boolean;
  /** A project on the computer already. */
  isProject: boolean;
  name: string;
}

/** The folders of one folder on a computer (Rust `FolderListing`). */
export interface FolderListing {
  folders: FolderEntry[];
  /** More folders than the computer sent (it sends 500 at most). */
  more: boolean;
  /** The folder listed, as the computer spells it. */
  path: string;
}

/** The module's events, by name. */
interface KriyonNativeEvents {
  onEntriesChanged: (event: EntriesChangedEvent) => void;
  onHostChanged: (summary: HostSummary) => void;
  onScreenFrame: (frame: ScreenFrameEvent) => void;
}

interface KriyonNativeModule {
  addListener: <E extends keyof KriyonNativeEvents>(
    event: E,
    listener: KriyonNativeEvents[E]
  ) => EventSubscription;
  /**
   * Saves a folder on a computer as a project, or first makes the one
   * folder `newFolder` inside it; resolves to the project's id (one it had
   * already, if the folder was one). Rejects `Unsupported` from a computer
   * too old for it.
   */
  addProject: (
    hostId: string,
    path: string,
    newFolder: string | null
  ) => Promise<string>;
  /** Whether this phone's alerts are on, as the person left them. */
  alertsOn: () => boolean;
  /**
   * The app lock as the person set it, as JSON: `{on, afterS}`, `on` null
   * until they choose (then it follows the role computers gave).
   */
  appLock: () => string;
  /** Stops the pairing in progress; the phone keeps nothing of it. */
  cancelPairing: () => Promise<void>;
  /**
   * Sends a message to Claude in a session this phone controls, as the
   * desktop's composer does: the computer types it, then Enter. Works with
   * the screen off; refused, in words, while a question shows. Resolves once
   * it reached the terminal.
   */
  compose: (hostId: string, sessionId: string, text: string) => Promise<void>;
  /**
   * A session's earlier output: what scrolled past in its terminal, as JSON
   * `{"cols", "bytes", "older"}` (raw bytes as base64; `""` when there was
   * none): its newest part unless `all`, with `older` the bytes left out.
   * Rejects, in words, when the computer is too old or it didn't come.
   */
  earlierOutput: (
    hostId: string,
    sessionId: string,
    all: boolean
  ) => Promise<string>;
  finishPairing: () => Promise<PairedHost>;
  forget: (hostId: string) => Promise<void>;
  /** Gives back typing control of a session: the computer holds it again. */
  giveBack: (hostId: string, sessionId: string) => Promise<void>;
  /**
   * Whether this build can get a push token at all: always on iPhone
   * (Apple's service is the system's); on Android, whether it was built
   * with a Firebase file.
   */
  hasPushService: () => boolean;
  hosts: () => Promise<PairedHost[]>;
  input: (
    hostId: string,
    sessionId: string,
    bytes: Uint8Array
  ) => Promise<void>;
  /**
   * The folders inside `path` on a computer, or its home folder for null,
   * as JSON ({@link FolderListing}). Rejects `Unsupported` from a computer
   * too old to browse.
   */
  listFolders: (hostId: string, path: string | null) => Promise<string>;
  /**
   * Asks the computer for the page of a session's readable view before what
   * it shows; it comes as an `onEntriesChanged` event. Resolves whether it
   * asked: not while a page is on its way, with nothing older, or from a
   * computer that doesn't page.
   */
  loadOlder: (hostId: string, sessionId: string) => Promise<boolean>;
  /** The theme the person picked for the phone, or "" to match the phone. */
  look: () => string;
  /**
   * Starts pairing; resolves to the code step as JSON: `{code, role,
   * expiresAtMs}`, the code to type into the computer, the role it offers
   * (`viewer` or `controller`) and until when (Unix ms) it waits.
   */
  pair: (inviteText: string) => Promise<string>;
  /**
   * Starts pairing with a computer on this phone's relay account, no QR
   * code (ADR-0067); resolves to the code step as `pair` does.
   */
  pairByAccount: (hostId: string) => Promise<string>;
  /** Our relay as it stands. */
  relay: () => Promise<PhoneRelay>;
  /** The relay account's subscription and devices: status only. */
  relayAccount: () => Promise<RelayAccount>;
  relayCancelSignIn: () => Promise<void>;
  /** Turns our relay on (this phone's pass is fetched) or off. */
  relaySetOn: (on: boolean) => Promise<PhoneRelay>;
  /** Starts a device sign-in: the code to show and the page to open. */
  relaySignIn: () => Promise<RelaySignIn>;
  /** Waits for the sign-in started last; whether it signed in. */
  /** Sign in through a paired computer (64 hex id): it approves the code. */
  relaySignInThrough: (host: string) => Promise<SharedSignIn>;
  relaySignOut: () => Promise<PhoneRelay>;
  relayWaitSignIn: () => Promise<boolean>;
  /**
   * This phone's own terminal size for a session, in columns and rows: the
   * computer gives it to the session once this phone types (ADR-0063), and
   * refuses one under 80 columns.
   */
  resize: (
    hostId: string,
    sessionId: string,
    cols: number,
    rows: number
  ) => Promise<void>;
  /**
   * Turns this phone's alerts on or off, kept for the next start: off, each
   * connected computer forgets its push token; on, each is given it again.
   */
  setAlerts: (on: boolean) => Promise<void>;
  /** Keeps the app lock: on, off or `null` (as the role says), and the
   *  seconds away that lock it again (0, 60, 300 or 900). */
  setAppLock: (on: boolean | null, afterS: number) => Promise<void>;
  /** Keeps the phone's theme: a desktop theme's id, or "" to match the
   *  phone's light or dark. */
  setLook: (id: string) => Promise<void>;
  /** Android: the app switcher shows no picture of the app while `on`. */
  setPrivateInSwitcher: (on: boolean) => Promise<void>;
  /**
   * Gives Rust this phone's raw push token (`apns` or `fcm`); each paired
   * computer gets it sealed for itself. Resolves to whether push is on (a
   * build without a push sender keeps nothing).
   */
  setPushToken: (token: string, platform: "apns" | "fcm") => Promise<boolean>;
  /**
   * Shows a session as the person wants it: open, its screen off, fresh
   * (as `onScreen` events, from a new snapshot) or kept as it is, and its
   * readable-view entries read (as `onEntriesChanged` events) or not; or
   * closed (it keeps running on the computer). Views are numbered in the order asked:
   * Rust takes only one newer than the last, and keeps it across links.
   * Rejects only for a computer not paired here.
   */
  setView: (
    hostId: string,
    sessionId: string,
    seq: number,
    open: boolean,
    screen: "fresh" | "kept" | "off",
    entries: boolean
  ) => Promise<void>;
  /**
   * Starts the device side, once per run (a later call returns the same
   * device, under its first name); resolves to this phone's id.
   */
  start: (deviceName: string) => Promise<string>;
  /**
   * Starts a session in a project on a computer, titled `title` or after
   * the project; resolves to its id once the computer answers. A refusal
   * rejects with code `Refused` and the words to show.
   */
  startSession: (
    hostId: string,
    projectId: string,
    title: string | null
  ) => Promise<string>;
  takeControl: (hostId: string, sessionId: string) => Promise<void>;
  wake: () => void;
}

export const KriyonNative =
  requireNativeModule<KriyonNativeModule>("KriyonNative");
