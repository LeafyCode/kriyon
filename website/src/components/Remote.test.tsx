import { render, screen, within } from "@testing-library/react";
import { afterEach, expect, test } from "vitest";
import { Remote } from "./Remote.tsx";

const SEE_PRICES = /SEE RELAY PRICES/;
const MONEY = /[$]|USD|LKR|Rs/;

afterEach(() => {
  document.body.innerHTML = "";
});

test("the free ways to connect are named free, and only the relay costs", () => {
  render(<Remote />);
  const ways = screen.getByRole("list", { name: "Ways to connect" });
  const items = within(ways).getAllByRole("listitem");

  expect(
    items.map((li) => li.querySelector("[data-cost]")?.textContent)
  ).toEqual(["FREE", "FREE", "PAID"]);
});

test("the relay's prices live on its own page, never typed in here", () => {
  render(<Remote />);

  expect(
    screen.getByRole("link", { name: SEE_PRICES }).getAttribute("href")
  ).toBe("/relay");
  // BisBig decides the currency per visitor: an amount written here would
  // show dollars to a buyer in Sri Lanka.
  expect(document.body.textContent).not.toMatch(MONEY);
});

test("the page says who sells the relay, the refund and the cancel rule", () => {
  render(<Remote />);
  const text = document.body.textContent ?? "";

  expect(text).toContain("BisBig, Leafy Code International's platform");
  // The rule is BisBig's: a monthly renewal is not refunded.
  expect(text).toContain(
    "refund within 14 days of your first payment or a yearly renewal"
  );
  expect(text).toContain("to the end of what you paid");
});

test("the copy makes no claim the relay can't keep", () => {
  render(<Remote />);
  const text = (document.body.textContent ?? "").toLowerCase();

  for (const claim of ["unlimited", "gdpr", "compliant", "sandbox"]) {
    expect(text).not.toContain(claim);
  }
});
