import { expect, test } from "@jest/globals";
import { marksOf } from "./marks.ts";

test("bold and code come out of Claude's words; the rest stays as written", () => {
  expect(marksOf("The latest is **4.6.7**, see `npm view`.")).toEqual([
    { text: "The latest is " },
    { bold: true, text: "4.6.7" },
    { text: ", see " },
    { code: true, text: "npm view" },
    { text: "." },
  ]);
});

test("a lone star or tick is only text", () => {
  expect(marksOf("2 * 3 and a ` tick")).toEqual([
    { text: "2 * 3 and a ` tick" },
  ]);
  expect(marksOf("")).toEqual([]);
});
