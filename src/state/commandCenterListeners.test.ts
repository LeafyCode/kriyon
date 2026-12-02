import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type {
  HeartbeatUpdate,
  StatusUpdate,
  UsageUpdate,
} from "../ipc/bridge.ts";
import {
  onFocusSession,
  onProjectAdded,
  onSessionActivity,
  onSessionBaseline,
  onSessionClaudeId,
  onSessionHandoff,
  onSessionHeartbeat,
  onSessionReady,
  onSessionStatus,
  onSessionTitle,
  onSessionUsage,
} from "../ipc/bridge.ts";
import type { ProjectRow } from "../types.ts";
import { installSessionListeners } from "./backendListeners.ts";
import { useCommandCenter } from "./commandCenter.ts";
import {
  installCommandCenterListeners,
  statusChangeAt,
} from "./commandCenterListeners.ts";
import { useSessions } from "./sessions.ts";

/** An unlisten no-op the mocked subscribers resolve to. */
function noop(): void {
  // Nothing to unlisten in the test double.
}

vi.mock("../ipc/bridge", () => ({
  onProjectAdded: vi.fn(() => Promise.resolve(noop)),
  onSessionAdded: vi.fn(() => Promise.resolve(noop)),
  onSessionBaseline: vi.fn(() => Promise.resolve(noop)),
  onSessionStatus: vi.fn(() => Promise.resolve(noop)),
  onSessionUsage: vi.fn(() => Promise.resolve(noop)),
  onSessionActivity: vi.fn(() => Promise.resolve(noop)),
  onSessionTitle: vi.fn(() => Promise.resolve(noop)),
  onSessionClaudeId: vi.fn(() => Promise.resolve(noop)),
  onSessionHandoff: vi.fn(() => Promise.resolve(noop)),
  onSessionReady: vi.fn(() => Promise.resolve(noop)),
  onSessionHeartbeat: vi.fn(() => Promise.resolve(noop)),
  onFocusSession: vi.fn(() => Promise.resolve(noop)),
  onSessionResources: vi.fn(() => Promise.resolve(noop)),
  onSessionSleeping: vi.fn(() => Promise.resolve(noop)),
  onSessionHooksOff: vi.fn(() => Promise.resolve(noop)),
  onWorkingTreeChanged: vi.fn(() => Promise.resolve(noop)),
  onPlanLimits: vi.fn(() => Promise.resolve(noop)),
  onCompanionChanged: vi.fn(() => Promise.resolve(noop)),
  // The sessions store saves a changed row.
  upsertSession: vi.fn(() => Promise.resolve()),
}));

const stops: Array<() => void> = [];

beforeEach(() => {
  vi.clearAllMocks();
  useCommandCenter.setState({ lastSeenMs: {}, lastChangeMs: {} });
});

afterEach(() => {
  while (stops.length > 0) {
    stops.pop()?.();
  }
});

/** Capture the callback handed to a mocked `on…` subscriber. */
function captured<T>(fn: { mock: { calls: unknown[][] } }): (u: T) => void {
  return fn.mock.calls[0]?.[0] as (u: T) => void;
}

test("onSessionHeartbeat feeds recordHeartbeat with the watcher time", async () => {
  stops.push(installCommandCenterListeners());
  await Promise.resolve();

  const cb = captured<HeartbeatUpdate>(
    onSessionHeartbeat as unknown as { mock: { calls: unknown[][] } }
  );
  cb({ sessionId: "s1", lastSeenMs: 12_345 });

  expect(useCommandCenter.getState().lastSeenMs.s1).toBe(12_345);
});

test("a status event records both a status change and liveness", async () => {
  stops.push(installCommandCenterListeners());
  await Promise.resolve();

  const before = Date.now();
  const cb = captured<StatusUpdate>(
    onSessionStatus as unknown as { mock: { calls: unknown[][] } }
  );
  cb({ sessionId: "s1", status: "waiting", summary: "blocked" });

  const cc = useCommandCenter.getState();
  expect(cc.lastChangeMs.s1).toBeGreaterThanOrEqual(before);
  expect(cc.lastSeenMs.s1).toBeGreaterThanOrEqual(before);
});

test("a usage event proves liveness via recordSeen", async () => {
  stops.push(installCommandCenterListeners());
  await Promise.resolve();

  const before = Date.now();
  const cb = captured<UsageUpdate>(
    onSessionUsage as unknown as { mock: { calls: unknown[][] } }
  );
  cb({
    sessionId: "s1",
    snapshot: {
      contextWindowSize: null,
      inputTokens: null,
      model: null,
      outputTokens: null,
      sessionId: null,
      usedPercentage: null,
    },
  });

  expect(useCommandCenter.getState().lastSeenMs.s1).toBeGreaterThanOrEqual(
    before
  );
  // No status change was recorded by a usage event.
  expect(useCommandCenter.getState().lastChangeMs.s1).toBeUndefined();
});

// Keep the other subscribers wired (smoke: the listeners install cleanly).
test("activity, title, claude-id, ready, handoff, and focus subscribers are installed", async () => {
  stops.push(installSessionListeners());
  await Promise.resolve();

  expect(onSessionActivity).toHaveBeenCalled();
  expect(onSessionTitle).toHaveBeenCalled();
  expect(onSessionClaudeId).toHaveBeenCalled();
  expect(onSessionReady).toHaveBeenCalled();
  expect(onSessionHandoff).toHaveBeenCalled();
  expect(onFocusSession).toHaveBeenCalled();
});

test("a baseline that came after the start's wait lands on its session", async () => {
  useSessions.setState({
    sessions: {
      s1: {
        archivedAt: null,
        baselineOid: null,
        claudeSessionId: null,
        createdAt: 1,
        cwd: "/repo",
        id: "s1",
        projectId: "p1",
        status: "idle",
        summary: "",
        title: "s1",
        titleLocked: false,
        worktreePath: null,
      },
    },
  });
  stops.push(installSessionListeners());
  await Promise.resolve();

  const cb = captured<{ baselineOid: string; sessionId: string }>(
    onSessionBaseline as unknown as { mock: { calls: unknown[][] } }
  );
  cb({ baselineOid: "late-oid", sessionId: "s1" });

  expect(useSessions.getState().sessions.s1?.baselineOid).toBe("late-oid");
});

test("a project a device added joins the sidebar", async () => {
  useSessions.setState({ projects: [] });
  stops.push(installSessionListeners());
  await Promise.resolve();

  const cb = captured<ProjectRow>(
    onProjectAdded as unknown as { mock: { calls: unknown[][] } }
  );
  const row: ProjectRow = {
    color: null,
    id: "/Users/me/app",
    name: "app",
    path: "/Users/me/app",
    setupCommand: null,
  };
  cb(row);
  // Heard twice: still one project.
  cb(row);

  expect(useSessions.getState().projects).toEqual([row]);
});

test("a launch replay never moves a session's recency", async () => {
  // A replay is history, not a change: stamping it "now" made every session
  // look just active after a restart, and stamping it with its own older
  // timestamp let opening a session make it look older than the Activity log
  // says. Past activity has one source, seeded for every session at hydrate.
  stops.push(installCommandCenterListeners());
  await Promise.resolve();
  useCommandCenter.getState().seedLastChange({ s1: 5000 });

  const cb = captured<StatusUpdate>(
    onSessionStatus as unknown as { mock: { calls: unknown[][] } }
  );
  // Shaped as an older backend sent it, with the replay's own timestamp.
  const replay = {
    lastEventAt: "1970-01-01T00:00:01.000Z",
    seeded: true,
    sessionId: "s1",
    status: "idle" as const,
    summary: "",
  };
  cb(replay);

  const cc = useCommandCenter.getState();
  expect(cc.lastChangeMs.s1).toBe(5000);
  // Nor is it liveness: a replay proves nothing about the watcher now.
  expect(cc.lastSeenMs.s1).toBeUndefined();
});

test("a live status update is recorded as now", () => {
  const live = statusChangeAt({
    seeded: false,
    sessionId: "s1",
    status: "running",
    summary: "",
  });
  expect(live).toBeGreaterThan(Date.now() - 5000);
});
