/**
 * The page's sections, in page order: the one list the nav, each section's
 * own heading (ManSection's rail, and the hero, install and origin titles)
 * and the page layout read, so an id, a name or the order can only change in
 * one place. `routes/index.test.tsx` checks the page keeps this order.
 * `inNav: false` sections are tracked as current (so the nav never claims you
 * are still in the last listed one) but get no nav link of their own.
 */
export const SECTIONS = [
  { id: "name", label: "NAME", inNav: true },
  { id: "synopsis", label: "SYNOPSIS", inNav: true },
  { id: "activity", label: "ACTIVITY", inNav: true },
  { id: "views", label: "VIEWS", inNav: true },
  { id: "sessions", label: "SESSIONS", inNav: true },
  { id: "remote", label: "REMOTE", inNav: true },
  { id: "source", label: "SOURCE", inNav: true },
  { id: "contribute", label: "CONTRIBUTE", inNav: true },
  { id: "install", label: "INSTALL", inNav: false },
  { id: "origin", label: "MADE IN SRI LANKA", inNav: false },
] as const;

/**
 * The relay page's sections (`/relay`), in page order, read the same way. It
 * has few enough links to show them in one row on anything wider than a phone.
 */
export const RELAY_SECTIONS = [
  { id: "price", label: "RELAY", inNav: true },
  { id: "need", label: "DO I NEED IT", inNav: false },
  { id: "private", label: "PRIVATE", inNav: false },
  { id: "setup", label: "SET IT UP", inNav: false },
  { id: "questions", label: "QUESTIONS", inNav: true },
] as const;

/** One section of a page, as its nav reads it. */
export interface Section {
  id: string;
  inNav: boolean;
  label: string;
}

export type SectionId = (typeof SECTIONS)[number]["id"];

export const SECTION_IDS: readonly SectionId[] = SECTIONS.map((s) => s.id);

export type RelaySectionId = (typeof RELAY_SECTIONS)[number]["id"];

/** A section's name, whichever page it is on: no id is on both. */
export function sectionLabel(id: SectionId | RelaySectionId): string {
  return [...SECTIONS, ...RELAY_SECTIONS].find((s) => s.id === id)?.label ?? id;
}
