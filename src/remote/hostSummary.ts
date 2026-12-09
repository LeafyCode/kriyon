/**
 * A paired computer as a device's screens show it: the summary Rust makes
 * (`kriyon_remote::device_view::HostSummary`, field for field), and what
 * both apps derive from it. Imports only the desktop's plain types and the
 * protocol's fixture, so the desktop's Other computers view and the phone
 * app (mobile/app) share it.
 */
import type { SessionStatus, StandingState } from "../types.ts";
import protocol from "./fixtures/protocol.json" with { type: "json" };
import type { LinkState } from "./remoteScreen.ts";

/** Who types into a session now, seen from this device. */
export type Typing = "host" | "you" | "other";

/** The question Claude's dialog asks, as a device shows it: options in order. */
export interface SessionQuestion {
  options: string[];
  text: string;
}

/** What a finished turn changed in the project. */
export interface DiffStat {
  added: number;
  files: number;
  removed: number;
}

/** One session on a paired computer. */
export interface SessionSummary {
  /** The running tool, as one line ("Bash · pnpm test"), while running. */
  activity?: string | null;
  dialogOpen: boolean;
  /** What the last turn changed; `null` when nothing or unknown. */
  diff?: DiffStat | null;
  id: string;
  lastChangeMs: number;
  /** This device may write to Claude now: it may type and no question
   *  shows (answered in the terminal). Rust always sends it. */
  mayCompose?: boolean;
  /** This device may type now: connected, a Controller, holding control. */
  mayType: boolean;
  needsYou: boolean;
  projectId: string;
  /** The open question while `dialogOpen`. */
  question?: SessionQuestion | null;
  /** When that question was asked (the computer's time, as text): tells
   *  it from another that reads the same. `null` with no question, or from
   *  a computer that doesn't say. */
  questionAskedAt?: string | null;
  /** When the running turn began (Unix ms), while running. */
  runningSinceMs?: number | null;
  standing: StandingState;
  status: SessionStatus;
  title: string;
  /** How the last turn ended: Claude's last reply or the report, in a line
   *  or two, once it has. */
  turnSummary?: string | null;
  /** `null` until the computer says who holds control. */
  typing: Typing | null;
}

/** A computer's Claude plan use: its window nearest the limit. */
export interface PlanUsage {
  /** When the window resets (Unix ms), if known. */
  resetsAtMs: number | null;
  /** A whole percent, 0 to 100. */
  usedPercent: number;
  /** The window's name, as the desktop says it ("5-hour limit"). */
  window: string;
}

/** A project on a paired computer, where a session can be started. */
export interface ProjectSummary {
  id: string;
  name: string;
  /** Every session in it is parked there. */
  parked: boolean;
}

/** A paired computer, as Rust summarizes it. */
export interface HostSummary {
  hostId: string;
  /** The name it said; `null` until it has. */
  hostName: string | null;
  /** When this device last heard from it (Unix ms), while not connected. */
  lastSeenMs?: number | null;
  link: LinkState;
  /** This device may start a session there now. */
  mayStart: boolean;
  /** How the link runs now, while connected. */
  path?: "direct" | "relay" | null;
  projects: ProjectSummary[];
  /** The last refusal it sent, by name (`NotInControl`). */
  refused: string | null;
  role: "viewer" | "controller" | null;
  sessions: SessionSummary[];
  /** Its Claude plan use, once it has said it. */
  usage?: PlanUsage | null;
}

/** One session that needs you, with its computer. */
export interface NeedsYou<Host> {
  host: Host;
  session: SessionSummary;
}

/**
 * Sessions that need you, in each computer's own order (the desktop's:
 * longest-waiting first): only on computers still paired (in `hosts`) and
 * connected, since nothing else can be acted on from here.
 */
export function needsYou<Host extends { hostId: string }>(
  hosts: Host[],
  summaries: Record<string, HostSummary>
): NeedsYou<Host>[] {
  return hosts.flatMap((host) => {
    const summary = summaries[host.hostId];
    if (summary?.link !== "connected") {
      return [];
    }
    return summary.sessions
      .filter((session) => session.needsYou)
      .map((session) => ({ host, session }));
  });
}

/**
 * Whether this device answers the dialog `session` shows: one shows, and the
 * computer lets this device type. Its choices then take free typing's place
 * (ADR-0063). The one rule for every screen, on the desktop and the phone.
 */
export function mayAnswer(session: SessionSummary | undefined): boolean {
  return Boolean(session?.dialogOpen && session.mayType);
}

/** A standing's label, in the desktop's words. */
export function standingLabel(standing: StandingState): string {
  switch (standing) {
    case "running":
      return "Running";
    case "awaiting_input":
      return "Awaiting input";
    case "changed":
      return "Changed";
    case "idle":
      return "Idle";
    case "unknown":
      return "Unknown";
    default: {
      // A standing Rust adds is a type error here, until it has its words.
      const added: never = standing;
      return added;
    }
  }
}

/**
 * How many sessions need you (see [`needsYou`]), counted without building
 * or sorting the list.
 */
export function needsYouCount<Host extends { hostId: string }>(
  hosts: Host[],
  summaries: Record<string, HostSummary>
): number {
  let count = 0;
  for (const host of hosts) {
    const summary = summaries[host.hostId];
    if (summary?.link === "connected") {
      count += summary.sessions.filter((session) => session.needsYou).length;
    }
  }
  return count;
}

/**
 * How every Kriyon pairing code begins: Rust's `INVITE_PREFIX`, read from
 * the fixture a Rust test keeps equal to it, never written out again here.
 */
export const PAIRING_CODE_PREFIX: string = protocol.invitePrefix;

/** The pairing code in scanned or pasted text, or `null` if there is none. */
export function pairingCodeFrom(text: string): string | null {
  const code = text.trim();
  return code.startsWith(PAIRING_CODE_PREFIX) ? code : null;
}
