import { expect, test } from "vitest";
import { RELAY_SECTIONS, SECTIONS, sectionLabel } from "./sections.ts";

test("no section id is on both pages, so each has one name", () => {
  const all = [...SECTIONS, ...RELAY_SECTIONS];

  expect(new Set(all.map((s) => s.id)).size).toBe(all.length);
  for (const { id, label } of all) {
    expect(sectionLabel(id)).toBe(label);
  }
});
