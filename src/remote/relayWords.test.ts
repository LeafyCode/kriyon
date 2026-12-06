import { expect, test } from "vitest";
import { sameNameNote } from "./relayWords.ts";

const NOW = Date.parse("2026-12-06T15:00:00.000Z");
const minutesAgo = (minutes: number) =>
  new Date(NOW - minutes * 60_000).toISOString();

test("a device with a name of its own needs nothing more", () => {
  const devices = [
    { lastPassAt: minutesAgo(5), name: "Studio" },
    { lastPassAt: minutesAgo(5), name: "Pixel" },
  ];
  expect(sameNameNote(devices[0], devices, NOW)).toBeNull();
});

test("devices sharing a name are told apart by when each last used the relay", () => {
  // Seen on a real phone: "Pair with DESKTOP-MC19178" twice, one an old
  // install on the same PC, and nothing to tell which was which.
  const devices = [
    { lastPassAt: minutesAgo(2 * 24 * 60), name: "DESKTOP-MC19178" },
    { lastPassAt: minutesAgo(5), name: "DESKTOP-MC19178" },
    { lastPassAt: null, name: "DESKTOP-MC19178" },
    { lastPassAt: minutesAgo(0), name: "DESKTOP-MC19178" },
    { lastPassAt: minutesAgo(3 * 60), name: "DESKTOP-MC19178" },
  ];
  expect(sameNameNote(devices[0], devices, NOW)).toBe("used 2 days ago");
  expect(sameNameNote(devices[1], devices, NOW)).toBe("used 5m ago");
  expect(sameNameNote(devices[2], devices, NOW)).toBe("not used yet");
  expect(sameNameNote(devices[3], devices, NOW)).toBe("used just now");
  expect(sameNameNote(devices[4], devices, NOW)).toBe("used 3h ago");
});
