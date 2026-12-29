import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { RELAY_SECTIONS } from "../lib/sections.ts";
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
const SEE_PRICE = /SEE THE PRICE/;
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

  await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());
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
  await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());

  fetch.mockImplementation(() =>
    Promise.resolve({ ok: true, status: 200, json: async () => PACKAGES })
  );
  fireEvent.click(screen.getByRole("button", { name: "TRY AGAIN" }));

  await waitFor(() =>
    expect(screen.getAllByRole("link", { name: START_TRIAL })).toHaveLength(2)
  );
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(screen.queryByRole("alert")).toBeNull();
});
