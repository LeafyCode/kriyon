import { render, screen, within } from "@testing-library/react";
import { afterEach, expect, test } from "vitest";
import { relayBuyUrl } from "../lib/relay.ts";
import { Remote } from "./Remote.tsx";

const BUY_YEARLY = /BUY YEARLY/;
const MONTHLY = /MONTHLY/;
const BUY_TEAM = /BUY FOR A TEAM/;

afterEach(() => {
  document.body.innerHTML = "";
});

test("the free ways to connect are named free, and only the relay costs", () => {
  render(<Remote />);
  const ways = screen.getByRole("list", { name: "Ways to connect" });
  const items = within(ways).getAllByRole("listitem");

  expect(
    items.map((li) => li.querySelector("[data-cost]")?.textContent)
  ).toEqual(["FREE", "FREE", "$5/MO · $48/YR"]);
});

test("each buy button sends the buyer to BisBig with its plan chosen", () => {
  render(<Remote />);

  expect(
    screen.getByRole("link", { name: BUY_YEARLY }).getAttribute("href")
  ).toBe(relayBuyUrl({ plan: "personal", interval: "yearly" }));
  expect(screen.getByRole("link", { name: MONTHLY }).getAttribute("href")).toBe(
    relayBuyUrl({ plan: "personal", interval: "monthly" })
  );
  expect(
    screen.getByRole("link", { name: BUY_TEAM }).getAttribute("href")
  ).toBe(relayBuyUrl({ plan: "team", interval: "yearly" }));
});

test("the page says who sells the relay, the refund and the cancel rule", () => {
  render(<Remote />);
  const text = document.body.textContent ?? "";

  expect(text).toContain("BisBig, Leafy Code International's platform");
  expect(text).toContain("refund within 14 days");
  expect(text).toContain("to the end of what you paid");
});

test("the copy makes no claim the relay can't keep", () => {
  render(<Remote />);
  const text = (document.body.textContent ?? "").toLowerCase();

  for (const claim of ["unlimited", "gdpr", "compliant", "sandbox"]) {
    expect(text).not.toContain(claim);
  }
});
