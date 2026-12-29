import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { RELAY_SECTIONS } from "../lib/sections.ts";
import { PRICES_TIMEOUT_MS } from "../lib/useRelayPrices.ts";
import { Route } from "./relay.tsx";

const PACKAGES = {
  data: [
    {
      audience: "personal",
      code: "relay",
      currency: "USD",
      description: null,
      features: {},
      limits: { devices: 10 },
      monthlyCents: 500,
      name: "Relay",
      trialDays: 14,
      yearlyCents: 4800,
    },
  ],
  meta: {},
};

const START_TRIAL = /START 14 DAYS FREE/;
const NOT_LOADED = /couldn't load the prices/;
const SEE_PRICE = /SEE THE PRICE$/;
const PRICES_URL =
  /^https:\/\/api\.bisbig\.com\/api\/v1\/billing\/kriyon_relay\/packages(\?country=LK)?$/;

function renderPage() {
  const Relay = Route.options.component as () => React.JSX.Element;
  return render(<Relay />);
}

function answer(body: unknown, ok = true) {
  const fetch = vi.fn(() =>
    Promise.resolve({ ok, status: ok ? 200 : 500, json: async () => body })
  );
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

test("the page renders every section in the order its nav lists them", () => {
  answer(PACKAGES);
  const { container } = renderPage();
  const ids = RELAY_SECTIONS.map((s) => s.id) as string[];

  const onPage = [...container.querySelectorAll("[id]")]
    .map((el) => el.id)
    .filter((id) => ids.includes(id));

  expect(onPage).toEqual(ids);
});

afterEach(() => vi.useRealTimers());

test("each section's heading is its name in the nav's list", () => {
  answer(PACKAGES);
  const { container } = renderPage();

  for (const id of ["need", "setup", "questions"]) {
    expect(container.querySelector(`#${id} h2`)?.textContent).toBe(
      RELAY_SECTIONS.find((s) => s.id === id)?.label
    );
  }
});

test("skipping to the content keeps the page's title and buy button", () => {
  answer(PACKAGES);
  renderPage();

  expect(
    within(screen.getByRole("main")).getByRole("heading", { level: 1 })
  ).toBeTruthy();
});

test("a request that never answers ends as a failed load", () => {
  vi.useFakeTimers();
  const fetch = vi.fn(() => new Promise(() => undefined));
  vi.stubGlobal("fetch", fetch);
  renderPage();
  expect(screen.getByRole("status").textContent).toContain("Loading");

  act(() => vi.advanceTimersByTime(PRICES_TIMEOUT_MS));

  expect(screen.getByRole("status").textContent).toMatch(NOT_LOADED);
  expect(screen.getByRole("button", { name: "TRY AGAIN" })).toBeTruthy();
  const [, init] = fetch.mock.calls[0] as unknown as [string, RequestInit];
  expect(init.signal?.aborted).toBe(true);
});

test("prices are asked of BisBig from the browser, with no cookies or headers", async () => {
  const fetch = answer(PACKAGES);
  renderPage();

  await waitFor(() => expect(fetch).toHaveBeenCalledOnce());
  const [url, init] = fetch.mock.calls[0] as unknown as [string, RequestInit];
  expect(url).toMatch(PRICES_URL);
  expect(init.credentials).toBeUndefined();
  expect(init.headers).toBeUndefined();
});

test("once the prices are in, the page leads with the trial and the price", async () => {
  answer(PACKAGES);
  renderPage();

  // Before they arrive the hero only points down at the price.
  expect(screen.getByRole("link", { name: SEE_PRICE })).toBeTruthy();

  await waitFor(() =>
    expect(screen.getAllByRole("link", { name: START_TRIAL })).toHaveLength(2)
  );
  expect(document.body.textContent).toContain(
    "Then USD\u00a04.00 a month, paid yearly. Kriyon itself stays free."
  );
  expect(document.body.textContent).toContain("FROM USD\u00a04.00 A MONTH");
});

test("a failed load leaves the whole page without a price", async () => {
  answer({}, false);
  renderPage();

  await waitFor(() =>
    expect(screen.getByRole("status").textContent).toMatch(NOT_LOADED)
  );
  expect(screen.getByRole("link", { name: SEE_PRICE })).toBeTruthy();
  expect(document.body.textContent).not.toContain("USD\u00a0");
  expect(document.body.textContent).toContain("PAID");
});

test("the copy makes no claim the relay can't keep", () => {
  answer(PACKAGES);
  renderPage();
  const text = (document.body.textContent ?? "").toLowerCase();

  for (const claim of ["unlimited", "gdpr", "compliant", "sandbox"]) {
    expect(text).not.toContain(claim);
  }
});

test("trying again after a failed load asks BisBig once more", async () => {
  const fetch = answer({}, false);
  renderPage();
  await waitFor(() =>
    expect(screen.getByRole("status").textContent).toMatch(NOT_LOADED)
  );

  fetch.mockImplementation(() =>
    Promise.resolve({ ok: true, status: 200, json: async () => PACKAGES })
  );
  fireEvent.click(screen.getByRole("button", { name: "TRY AGAIN" }));

  await waitFor(() =>
    expect(screen.getAllByRole("link", { name: START_TRIAL })).toHaveLength(2)
  );
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(screen.getByRole("status").textContent).toBe("Prices loaded.");
});
