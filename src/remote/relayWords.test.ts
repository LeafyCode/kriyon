import { expect, test } from "vitest";
import {
  deviceCountWords,
  deviceLimitNotes,
  sameNameNote,
  subscriptionWords,
} from "./relayWords.ts";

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

test("the device count comes from the package's own limit, never a fixed 10", () => {
  expect(deviceCountWords(3, 25)).toBe("3 of 25 devices.");
  expect(deviceCountWords(10, 10)).toBe("10 of 10 devices.");
  // A package with no limit says so, with no made-up total.
  expect(deviceCountWords(1, null)).toBe(
    "1 device. Your package sets no limit."
  );
  expect(deviceCountWords(12, null)).toBe(
    "12 devices. Your package sets no limit."
  );
});

test("a package of one device says so in the singular, as the API does", () => {
  expect(
    deviceLimitNotes({ deviceLimit: 1, newDeviceLimitReached: false, used: 1 })
  ).toEqual([
    "You've used the 1 device in your package. Remove it to add another. Need more than 1 device per person? Contact us.",
  ]);
});

test("the package's limit and the daily limit on new devices each say their own thing", () => {
  const PACKAGE =
    "You've used all 25 devices in your package. Remove one to add another. Need more than 25 devices per person? Contact us.";
  const DAILY = "You've added 30 devices today. Try again tomorrow.";
  expect(
    deviceLimitNotes({ deviceLimit: 25, newDeviceLimitReached: false, used: 3 })
  ).toEqual([]);
  expect(
    deviceLimitNotes({
      deviceLimit: 25,
      newDeviceLimitReached: false,
      used: 25,
    })
  ).toEqual([PACKAGE]);
  expect(
    deviceLimitNotes({ deviceLimit: 25, newDeviceLimitReached: true, used: 3 })
  ).toEqual([DAILY]);
  expect(
    deviceLimitNotes({ deviceLimit: 25, newDeviceLimitReached: true, used: 26 })
  ).toEqual([PACKAGE, DAILY]);
  // No limit on the package: only the daily one can stop a new device. An older
  // reply without the daily field reads as "not reached".
  expect(
    deviceLimitNotes({
      deviceLimit: null,
      newDeviceLimitReached: true,
      used: 99,
    })
  ).toEqual([DAILY]);
  expect(deviceLimitNotes({ deviceLimit: null, used: 99 })).toEqual([]);
});

test("no seat, a declined renewal and an ended subscription say what the contract says", () => {
  const words = (state: string | null) =>
    subscriptionWords({
      blocked: false,
      onTrial: false,
      paidUntil: state === null ? null : "2026-12-13T00:00:00.000Z",
      state,
    });
  // Null is "no seat": never subscribed, or a team took the seat back.
  expect(words(null)).toBe("No subscription, and no seat from a team.");
  // A declined renewal ends relay access until it is paid.
  expect(words("past_due")).toBe(
    "A renewal payment was declined, so our relay can't be used until it is paid. It is tried again for a few days."
  );
  // Expired: the renewal failed for good, or the paid time ran out after a cancel.
  expect(words("expired")).toBe(
    "Ended: the renewal failed, or the paid time ran out after a cancel."
  );
});

test("a free trial is never called paid, cancelled or not", () => {
  // Nothing has been paid yet: the date is when the trial ends.
  const paidUntil = "2026-12-13T00:00:00.000Z";
  const day = new Date(paidUntil).toLocaleDateString();
  const words = (state: string, onTrial: boolean) =>
    subscriptionWords({ blocked: false, onTrial, paidUntil, state });
  expect(words("active", true)).toBe(`Free trial until ${day}.`);
  expect(words("canceled", true)).toBe(
    `Canceled. Free trial until ${day} still counts.`
  );
  expect(words("active", false)).toBe(
    `Active, renews automatically. Paid until ${day}.`
  );
  expect(words("canceled", false)).toBe(
    `Canceled. Paid time until ${day} still counts.`
  );
});
