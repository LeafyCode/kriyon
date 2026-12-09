/**
 * What Home and the session screens show, worked out from Rust's
 * summaries: each session's kind and its word, the at-a-glance counts, the
 * cards that need you, a computer's own rows and its link line, and the
 * projects a new session can start in. Pure, so the screens only render.
 */
import {
  type HostSummary,
  needsYou,
  type SessionSummary,
} from "../../../../src/remote/hostSummary.ts";

/** What a session needs, most first. */
export type Kind = "asking" | "yourTurn" | "running" | "idle";

/** A status pill's colour family; its word is what it says. */
export type Tone = "amber" | "green" | "blue" | "plain";

export function kindOf(session: SessionSummary): Kind {
  // A dialog that isn't asking you (a menu open) isn't a question.
  if (session.dialogOpen && session.needsYou) {
    return "asking";
  }
  if (session.needsYou) {
    return "yourTurn";
  }
  return session.standing === "running" ? "running" : "idle";
}

/**
 * Why a message can't go to `session` on `host` now, or `null` when it can.
 * The computer's word decides (`mayCompose`); this only says which of its
 * reasons it is, most telling first.
 */
export function composeLine(
  host: HostSummary | undefined,
  session: SessionSummary | undefined
): string | null {
  if (session?.mayCompose) {
    return null;
  }
  if (host?.role !== "controller") {
    return "This phone may only watch.";
  }
  // Away first: what the computer last said of the session no longer holds.
  if (host.link !== "connected") {
    return "Not connected to that computer: messages can't go now.";
  }
  if (!session) {
    return "This session has ended.";
  }
  // A connected Controller composes unless a dialog shows.
  return "Typing is off while Claude asks.";
}

/** The cards under Needs you, in each computer's order: asking or your turn. */
export function needsYouCards<Host extends { hostId: string }>(
  hosts: Host[],
  states: Record<string, HostSummary>
): { host: Host; kind: Kind; session: SessionSummary }[] {
  return needsYou(hosts, states).map(({ host, session }) => ({
    host,
    kind: kindOf(session),
    session,
  }));
}

/** A session with the computer it runs on. */
export interface Placed<Host> {
  host: Host;
  session: SessionSummary;
}

/**
 * Home's lists below Needs you: running sessions, idle ones newest first
 * (across every connected computer), and the computers that aren't
 * connected, which Home names in one line.
 */
export function homeLists<Host extends { hostId: string }>(
  hosts: Host[],
  states: Record<string, HostSummary>
): { away: Host[]; idle: Placed<Host>[]; running: Placed<Host>[] } {
  const running: Placed<Host>[] = [];
  const idle: Placed<Host>[] = [];
  const away: Host[] = [];
  for (const host of hosts) {
    const summary = states[host.hostId];
    if (summary?.link !== "connected") {
      away.push(host);
      continue;
    }
    for (const session of summary.sessions) {
      const kind = kindOf(session);
      if (kind === "running") {
        running.push({ host, session });
      } else if (kind === "idle") {
        idle.push({ host, session });
      }
    }
  }
  idle.sort((a, b) => b.session.lastChangeMs - a.session.lastChangeMs);
  return { away, idle, running };
}

/** The computer Home's New session starts on: the first that allows it. */
export function startHost<Host extends { hostId: string }>(
  hosts: Host[],
  states: Record<string, HostSummary>
): Host | null {
  return (
    hosts.find((host) => {
      const summary = states[host.hostId];
      return summary?.link === "connected" && summary.mayStart;
    }) ?? null
  );
}

/** How long ago `sinceMs` was, short ("4m"); `null` when it isn't known. */
export function ageText(sinceMs: number, nowMs: number): string | null {
  if (sinceMs <= 0) {
    return null;
  }
  const seconds = Math.max(0, Math.floor((nowMs - sinceMs) / 1000));
  if (seconds < 60) {
    return "now";
  }
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) {
    return `${minutes}m`;
  }
  const hours = Math.floor(minutes / 60);
  return hours < 24 ? `${hours}h` : `${Math.floor(hours / 24)}d`;
}

const two = (n: number) => String(n).padStart(2, "0");

/** How long a turn has run, as a clock ("3:12", "1:02:03"). */
export function runningFor(sinceMs: number, nowMs: number): string {
  const seconds = Math.max(0, Math.floor((nowMs - sinceMs) / 1000));
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  return hours > 0
    ? `${hours}:${two(minutes)}:${two(rest)}`
    : `${minutes}:${two(rest)}`;
}

/** A session's status pill: always a word, never colour alone. */
export function pillFor(
  session: SessionSummary,
  nowMs: number
): { label: string; tone: Tone } {
  const age = ageText(session.lastChangeMs, nowMs);
  const aged = (word: string) =>
    age && age !== "now" ? `${word} · ${age}` : word;
  switch (kindOf(session)) {
    case "asking":
      return { label: aged("Asking"), tone: "amber" };
    case "yourTurn":
      return { label: aged("Your turn"), tone: "green" };
    case "running":
      return {
        label: session.runningSinceMs
          ? `Running ${runningFor(session.runningSinceMs, nowMs)}`
          : "Running",
        tone: "blue",
      };
    default:
      // Not known (the computer's hooks are off) is never said as Idle.
      return {
        label: session.standing === "unknown" ? "Unknown" : "Idle",
        tone: "plain",
      };
  }
}

const ROLE_WORDS = { controller: "Controller", viewer: "Viewer" } as const;

/** This device's role on a computer, in a word; `null` while not known. */
export function roleWord(role: "controller" | "viewer" | null): string | null {
  return role ? ROLE_WORDS[role] : null;
}

/** How long a computer is dialed without an answer before it says so. */
const DIAL_PATIENCE_MS = 30_000;

/**
 * How long a computer heard from before may be gone before it says it can't
 * be reached: a dropped link comes back well within it, a closed app never.
 */
const GONE_PATIENCE_MS = 5 * 60_000;

/**
 * A computer heard from before and away now: reconnecting while a dropped
 * link may still come back, then that it can't be reached; with when it
 * was last seen, when known.
 */
function lostWords(lastSeenMs: number | null | undefined, nowMs: number) {
  if (!lastSeenMs) {
    return ["Reconnecting"];
  }
  const gone = nowMs - lastSeenMs >= GONE_PATIENCE_MS;
  const words = [gone ? "Can't reach it now" : "Reconnecting"];
  const seen = ageText(lastSeenMs, nowMs);
  if (seen) {
    words.push(seen === "now" ? "last seen just now" : `last seen ${seen} ago`);
  }
  return words;
}

/**
 * A computer's line under its name: its link, path and this phone's role.
 * `dialingSinceMs` is when dialing it began without an answer (the store's
 * `dialingSince`): a computer that is off, or no longer has Kriyon, says it
 * can't be reached instead of "Connecting…" forever.
 */
export function linkWords(
  summary: HostSummary | undefined,
  nowMs: number,
  dialingSinceMs?: number
): string {
  const waitedTooLong =
    dialingSinceMs !== undefined && nowMs - dialingSinceMs >= DIAL_PATIENCE_MS;
  const dialing = summary === undefined || summary.link === "connecting";
  if (dialing && !summary?.lastSeenMs && waitedTooLong) {
    return "Can't reach it now · still trying";
  }
  if (!summary) {
    return "Connecting…";
  }
  const role = roleWord(summary.role);
  const parts: string[] = [];
  // Rust says "lost" for one that went quiet and for one heard from before
  // and dialed again alike: both are reconnecting.
  switch (summary.link) {
    case "connected":
      parts.push("Connected");
      if (summary.path === "direct") {
        parts.push("direct");
      } else if (summary.path === "relay") {
        parts.push("through the relay");
      }
      break;
    case "lost":
      parts.push(...lostWords(summary.lastSeenMs, nowMs));
      break;
    case "removed":
      return "Removed from that computer · pair again to use it";
    default:
      return "Connecting…";
  }
  if (role) {
    parts.push(role);
  }
  return parts.join(" · ");
}

/** The projects a new session can start in, with how full each is. */
export function projectChoices(
  summary: HostSummary
): { id: string; name: string; note: string; parked: boolean }[] {
  return summary.projects.map((project) => {
    const open = summary.sessions.filter(
      (s) => s.projectId === project.id
    ).length;
    let note: string;
    if (project.parked) {
      note = "Parked";
    } else if (open === 0) {
      note = "No open sessions";
    } else {
      note = open === 1 ? "1 open session" : `${open} open sessions`;
    }
    return { id: project.id, name: project.name, note, parked: project.parked };
  });
}

/** This phone's key as people compare it: twelve hex digits, in fours. */
export function shortKey(deviceId: string | null): string {
  if (!deviceId) {
    return "";
  }
  return (deviceId.slice(0, 12).match(/.{1,4}/g) ?? []).join("·");
}

/**
 * What a session's screen says while its computer can't be reached (its
 * link lost, or connecting again after it was heard from), with a way to
 * dial it now; `null` while connected, or on a first connect.
 */
export function unreachableLine(
  summary: HostSummary | undefined
): string | null {
  if (!summary) {
    return null;
  }
  return summary.link === "lost"
    ? `Can't reach ${summary.hostName || "that computer"} right now. It may be asleep or offline; Kriyon keeps trying.`
    : null;
}
