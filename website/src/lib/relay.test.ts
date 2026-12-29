import { expect, test } from "vitest";
import {
  buyLabel,
  formatMoney,
  intervalsOnSale,
  leadOffer,
  lowestOffer,
  monthsFreeYearly,
  packagesFor,
  parsePackages,
  type RelayPackage,
  relayBuyUrl,
  relayPricesUrl,
  shownPrice,
  yearlySavingCents,
} from "./relay.ts";

function pkg(over: Partial<RelayPackage> = {}): RelayPackage {
  return {
    audience: "personal",
    code: "relay",
    currency: "USD",
    description: null,
    devices: 10,
    monthlyCents: 500,
    name: "Relay",
    trialDays: 14,
    yearlyCents: 4800,
    ...over,
  };
}

const TEAM = pkg({
  audience: "team",
  code: "relay_team",
  monthlyCents: 600,
  name: "Relay for teams",
  yearlyCents: 6000,
});

// Where the prices come from is BisBig's rule: its API decides rupees or
// dollars from the visitor's own connection, so the page only ever adds a
// country when the device is on Sri Lankan time.

test("the price list is asked for with no country outside Sri Lankan time", () => {
  expect(relayPricesUrl("Europe/Berlin")).toBe(
    "https://api.bisbig.com/api/v1/billing/kriyon_relay/packages"
  );
});

test("a device on Sri Lankan time asks for Sri Lanka's prices", () => {
  expect(relayPricesUrl("Asia/Colombo")).toBe(
    "https://api.bisbig.com/api/v1/billing/kriyon_relay/packages?country=LK"
  );
});

test("a price list reads from BisBig's envelope", () => {
  const body = {
    data: [
      {
        audience: "personal",
        code: "relay",
        currency: "LKR",
        description: "For one person.",
        features: { relay: true },
        limits: { devices: 10, somethingNew: 3 },
        monthlyCents: 98_000,
        name: "Relay",
        trialDays: 14,
        yearlyCents: 980_000,
      },
    ],
    meta: {},
  };

  expect(parsePackages(body)).toEqual([
    {
      audience: "personal",
      code: "relay",
      currency: "LKR",
      description: "For one person.",
      devices: 10,
      monthlyCents: 98_000,
      name: "Relay",
      trialDays: 14,
      yearlyCents: 980_000,
    },
  ]);
});

test("a package with no trial field has no trial, and no limit reads as none", () => {
  const [one] = parsePackages({
    data: [
      {
        audience: "any",
        code: "relay",
        currency: "USD",
        description: null,
        limits: { devices: null },
        monthlyCents: 500,
        name: "Relay",
        yearlyCents: null,
      },
    ],
  });

  expect(one?.trialDays).toBeNull();
  expect(one?.devices).toBeNull();
  expect(one?.yearlyCents).toBeNull();
});

test("a package the page can't read is left out, never shown with a guess", () => {
  const good = {
    audience: "personal",
    code: "relay",
    currency: "USD",
    limits: {},
    monthlyCents: 500,
    name: "Relay",
    yearlyCents: 4800,
  };

  const read = parsePackages({
    data: [
      good,
      { ...good, code: "bad_price", monthlyCents: "5" },
      { ...good, code: "bad_currency", currency: "$" },
      { ...good, audience: "everyone", code: "bad_audience" },
      { ...good, code: "negative", yearlyCents: -1 },
      "not a package",
    ],
  });

  expect(read.map((p) => p.code)).toEqual(["relay"]);
  expect(read[0]?.devices).toBeUndefined();
});

test("a reply that is not a price list is an error", () => {
  expect(() => parsePackages({ error: { code: "NOPE" } })).toThrow();
  expect(() => parsePackages(null)).toThrow();
});

test("a list with nothing readable in it is an error, not an empty shop", () => {
  // Only an empty list means "not on sale"; this is a list we can't read.
  expect(() =>
    parsePackages({ data: [{ code: "relay", price: 5 }, "?"] })
  ).toThrow();
  expect(parsePackages({ data: [] })).toEqual([]);
});

test("amounts carry the currency's code and two decimals, never a symbol", () => {
  expect(formatMoney(500, "USD")).toBe("USD\u00a05.00");
  expect(formatMoney(98_000, "LKR")).toBe("LKR\u00a0980.00");
  expect(formatMoney(980_000, "LKR")).toBe("LKR\u00a09,800.00");
});

test("each buyer sees their own packages, and ones sold to anyone", () => {
  const any = pkg({ audience: "any", code: "relay_any" });
  const all = [pkg(), TEAM, any];

  expect(packagesFor(all, "me").map((p) => p.code)).toEqual([
    "relay",
    "relay_any",
  ]);
  expect(packagesFor(all, "team").map((p) => p.code)).toEqual([
    "relay_team",
    "relay_any",
  ]);
});

test("an interval nothing is sold for is not offered", () => {
  expect(intervalsOnSale([pkg()])).toEqual(["monthly", "yearly"]);
  expect(intervalsOnSale([pkg({ yearlyCents: null })])).toEqual(["monthly"]);
  expect(intervalsOnSale([pkg({ monthlyCents: null })])).toEqual(["yearly"]);
  expect(intervalsOnSale([])).toEqual([]);
});

test("months free on yearly is whole months, and only when every package agrees", () => {
  // 12 x 5.00 - 48.00 = 12.00 saved = 2.4 months: 2, never 3.
  expect(monthsFreeYearly([pkg()])).toBe(2);
  expect(monthsFreeYearly([pkg(), TEAM])).toBe(2);
  expect(monthsFreeYearly([pkg(), pkg({ yearlyCents: 5500 })])).toBeNull();
  expect(monthsFreeYearly([pkg({ yearlyCents: 6000 })])).toBeNull();
  expect(monthsFreeYearly([pkg({ yearlyCents: null })])).toBeNull();
});

test("a yearly price shows by the month only when it divides exactly", () => {
  expect(shownPrice(pkg(), "yearly")).toEqual({ cents: 400, per: "month" });
  // 9,800.00 a year is 816.666… a month: show what is charged instead.
  expect(shownPrice(pkg({ yearlyCents: 980_000 }), "yearly")).toEqual({
    cents: 980_000,
    per: "year",
  });
  expect(shownPrice(pkg(), "monthly")).toEqual({ cents: 500, per: "month" });
  expect(shownPrice(pkg({ yearlyCents: null }), "yearly")).toBeNull();
});

test("what a year saves over twelve months is worked out, never typed in", () => {
  expect(yearlySavingCents(pkg())).toBe(1200);
  expect(yearlySavingCents(pkg({ yearlyCents: 6000 }))).toBeNull();
  expect(yearlySavingCents(pkg({ monthlyCents: null }))).toBeNull();
});

test("the offer the page leads with is the first personal package, yearly", () => {
  expect(leadOffer([TEAM, pkg()])).toEqual({
    interval: "yearly",
    pkg: pkg(),
    price: { cents: 400, per: "month" },
  });
  expect(leadOffer([pkg({ yearlyCents: null })])?.interval).toBe("monthly");
  expect(leadOffer([TEAM])).toBeNull();
  expect(leadOffer([])).toBeNull();
});

test("the lowest offer is the smallest amount shown, wherever it is listed", () => {
  const dear = pkg({
    code: "relay_plus",
    monthlyCents: 900,
    yearlyCents: 9600,
  });
  expect(lowestOffer([dear, pkg()])?.pkg.code).toBe("relay");
  expect(lowestOffer([dear, pkg()])?.price).toEqual({
    cents: 400,
    per: "month",
  });
  // 980.00 a month is on sale, so "from 9,800.00 a year" would be wrong.
  const rupees = pkg({
    currency: "LKR",
    monthlyCents: 98_000,
    yearlyCents: 980_000,
  });
  expect(lowestOffer([rupees])?.price).toEqual({ cents: 98_000, per: "month" });
  // A seat's price is not one person's.
  expect(lowestOffer([TEAM])).toBeNull();
});

test("a buy button offers the trial, or names the package without one", () => {
  expect(buyLabel(pkg())).toBe("START 14 DAYS FREE");
  expect(buyLabel(pkg({ trialDays: null }))).toBe("GET RELAY");
});

// The buy link's shape is BisBig's (the relay pass contract in
// docs/superpowers/specs, "Buying"): its
// sign-up page, with the buy page and the choices as the return address. It
// forwards someone already signed in.

test("a buy link signs the buyer up and returns them to the chosen package", () => {
  const url = new URL(
    relayBuyUrl({ code: "relay", interval: "yearly", team: false })
  );

  expect(url.origin + url.pathname).toBe("https://platform.bisbig.com/sign-up");
  expect(url.search).toBe(
    "?redirect=%2Fsubscriptions%3Fmodule%3Dkriyon_relay%26package%3Drelay%26interval%3Dyearly"
  );
});

test("a team buy link also says it is for a team", () => {
  const url = new URL(
    relayBuyUrl({ code: "relay_team", interval: "monthly", team: true })
  );

  expect(url.searchParams.get("redirect")).toBe(
    "/subscriptions?module=kriyon_relay&package=relay_team&interval=monthly&for=team"
  );
});
