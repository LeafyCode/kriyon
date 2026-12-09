import { expect, test } from "vitest";
import { RELAY_PLANS, relayBuyUrl, yearlySaving } from "./relay.ts";

// The buy link's shape is BisBig's contract (relay-pass.md, "Buying"):
// /subscriptions with module, package and interval; for=team for a team.

test("a personal buy link opens BisBig's relay page with the plan chosen", () => {
  const url = new URL(relayBuyUrl({ plan: "personal", interval: "yearly" }));

  expect(url.origin + url.pathname).toBe(
    "https://platform.bisbig.com/subscriptions"
  );
  expect(Object.fromEntries(url.searchParams)).toEqual({
    module: "kriyon_relay",
    package: "relay",
    interval: "yearly",
  });
});

test("a team buy link asks for the team package and a team", () => {
  const url = new URL(relayBuyUrl({ plan: "team", interval: "monthly" }));

  expect(Object.fromEntries(url.searchParams)).toEqual({
    module: "kriyon_relay",
    package: "relay_team",
    interval: "monthly",
    for: "team",
  });
});

test("the yearly saving is worked out from the prices, never typed in", () => {
  expect(yearlySaving(RELAY_PLANS.personal)).toBe(20);
  expect(yearlySaving(RELAY_PLANS.team)).toBe(17);
});
