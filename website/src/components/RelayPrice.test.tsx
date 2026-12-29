import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import type { RelayPackage } from "../lib/relay.ts";
import type { RelayPrices } from "../lib/useRelayPrices.ts";
import { RelayPrice } from "./RelayPrice.tsx";

const PERSONAL: RelayPackage = {
  audience: "personal",
  code: "relay",
  currency: "USD",
  description: null,
  devices: 10,
  monthlyCents: 500,
  name: "Relay",
  trialDays: 14,
  yearlyCents: 4800,
};
const TEAM: RelayPackage = {
  ...PERSONAL,
  audience: "team",
  code: "relay_team",
  monthlyCents: 600,
  name: "Relay for teams",
  yearlyCents: 6000,
};

const START_TRIAL = /START 14 DAYS FREE/;
const GET_RELAY = /GET RELAY/;
const SYMBOL = /[$]|Rs/;
const AMOUNT = /\d\.\d\d/;

function ready(...packages: RelayPackage[]): RelayPrices {
  return { status: "ready", packages };
}

function show(prices: RelayPrices, onRetry = vi.fn()) {
  render(<RelayPrice onRetry={onRetry} prices={prices} />);
  return onRetry;
}

function pressed(name: string | RegExp): boolean {
  return (
    screen.getByRole("button", { name }).getAttribute("aria-pressed") === "true"
  );
}

test("it opens on the personal package, paid yearly, priced by the month", () => {
  show(ready(PERSONAL, TEAM));

  expect(pressed("Just me")).toBe(true);
  expect(pressed("Pay yearly · 2 months free")).toBe(true);
  const card = screen.getByRole("article", { name: "Relay" });
  expect(card.textContent).toContain("USD 4.00 a month");
  expect(card.textContent).toContain(
    "USD\u00a048.00 once a year. That is USD\u00a012.00 less than paying monthly."
  );
  expect(screen.queryByRole("article", { name: "Relay for teams" })).toBeNull();
});

test("paying monthly shows the monthly price", () => {
  show(ready(PERSONAL));

  fireEvent.click(screen.getByRole("button", { name: "Pay monthly" }));

  const card = screen.getByRole("article", { name: "Relay" });
  expect(card.textContent).toContain("USD 5.00 a month");
  expect(card.textContent).toContain("Charged every month until you cancel.");
});

test("a team sees its own package, priced a seat", () => {
  show(ready(PERSONAL, TEAM));

  fireEvent.click(screen.getByRole("button", { name: "My team" }));

  const card = screen.getByRole("article", { name: "Relay for teams" });
  expect(card.textContent).toContain("USD 5.00 a seat, a month");
  expect(card.textContent).toContain("One bill");
  expect(screen.queryByRole("article", { name: "Relay" })).toBeNull();
});

test("each buy button carries the package, the interval and the buyer", () => {
  show(ready(PERSONAL, TEAM));
  const redirect = () =>
    new URL(
      screen.getByRole("link", { name: START_TRIAL }).getAttribute("href") ?? ""
    ).searchParams.get("redirect");

  expect(redirect()).toBe(
    "/subscriptions?module=kriyon_relay&package=relay&interval=yearly"
  );

  fireEvent.click(screen.getByRole("button", { name: "Pay monthly" }));
  fireEvent.click(screen.getByRole("button", { name: "My team" }));

  expect(redirect()).toBe(
    "/subscriptions?module=kriyon_relay&package=relay_team&interval=monthly&for=team"
  );
});

test("a visitor in Sri Lanka sees rupees only, as the amount charged", () => {
  show(
    ready({
      ...PERSONAL,
      currency: "LKR",
      monthlyCents: 98_000,
      yearlyCents: 980_000,
    })
  );

  const card = screen.getByRole("article", { name: "Relay" });
  // 9,800.00 a year does not divide into months, so the year is shown.
  expect(card.textContent).toContain("LKR 9,800.00 a year");
  expect(card.textContent).toContain(
    "That is LKR\u00a01,960.00 less than paying monthly."
  );
  expect(card.textContent).not.toContain("USD");
  expect(card.textContent).not.toMatch(SYMBOL);
});

test("limits and the trial come from the package, and a missing one is left out", () => {
  show(ready({ ...PERSONAL, devices: null, trialDays: null }));
  const card = screen.getByRole("article", { name: "Relay" });
  const terms = within(card)
    .getAllByRole("term")
    .map((dt) => dt.textContent);

  // Alerts are free on every way to connect: never listed as bought here.
  expect(terms).toEqual(["Devices", "Money back", "Cancel"]);
  expect(card.textContent).toContain("No limit");
  expect(card.textContent).not.toContain("trial");
  expect(screen.getByRole("link", { name: GET_RELAY })).toBeTruthy();
});

test("an interval nothing is sold for is not offered", () => {
  show(ready({ ...PERSONAL, yearlyCents: null }));

  expect(screen.queryByRole("button", { name: "Pay monthly" })).toBeNull();
  expect(screen.getByRole("article").textContent).toContain("USD 5.00 a month");
});

test("months free is left off when the packages disagree", () => {
  show(ready(PERSONAL, { ...PERSONAL, code: "relay_plus", yearlyCents: 5500 }));

  expect(screen.getByRole("button", { name: "Pay yearly" })).toBeTruthy();
});

test("until the prices arrive the page shows none", () => {
  show({ status: "loading" });

  expect(screen.getByText("Loading the prices…")).toBeTruthy();
  expect(screen.queryByRole("article")).toBeNull();
  expect(document.body.textContent).not.toMatch(AMOUNT);
});

test("a failed load says so plainly, with no prices and a way to try again", () => {
  const onRetry = show({ status: "failed" });

  expect(screen.getByRole("status").textContent).toContain(
    "We couldn't load the prices just now."
  );
  expect(screen.queryByRole("article")).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "TRY AGAIN" }));
  expect(onRetry).toHaveBeenCalledOnce();
});

test("one status line tells every state, and keeps the focus on a retry", () => {
  const retry = vi.fn();
  const { rerender } = render(
    <RelayPrice onRetry={retry} prices={{ status: "failed" }} />
  );
  const status = screen.getByRole("status");
  fireEvent.click(screen.getByRole("button", { name: "TRY AGAIN" }));
  expect(document.activeElement).toBe(status);

  rerender(<RelayPrice onRetry={retry} prices={{ status: "loading" }} />);
  expect(screen.getByRole("status")).toBe(status);
  expect(status.textContent).toBe("Loading the prices…");

  rerender(<RelayPrice onRetry={retry} prices={ready(PERSONAL)} />);
  expect(screen.getByRole("status")).toBe(status);
  expect(status.textContent).toBe("Prices loaded.");
  expect(document.activeElement).toBe(status);
});

test("the prerendered page leads to BisBig when no script ever loads prices", () => {
  show({ status: "loading" });

  const link = screen.getByRole("link", { name: "SEE THE PRICES ON BISBIG" });
  const url = new URL(link.getAttribute("href") ?? "");
  expect(url.searchParams.get("redirect")).toBe(
    "/subscriptions?module=kriyon_relay"
  );
});

test("with nothing on sale it says so and shows no prices", () => {
  show(ready());

  expect(
    screen.getByText("Kriyon relay isn't available for individuals right now.")
  ).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "My team" }));

  expect(
    screen.getByText("Kriyon relay isn't available for teams right now.")
  ).toBeTruthy();
});

test("the country lookup is credited beside the prices", () => {
  show(ready(PERSONAL));

  expect(
    screen
      .getByRole("link", { name: "IP Geolocation by DB-IP" })
      .getAttribute("href")
  ).toBe("https://db-ip.com");
});
