/**
 * The inline marks in Claude's messages, for the readable view: **bold**
 * and `code`. Anything else (headings, lists, links) stays as written, so
 * nothing Claude wrote is ever lost to a parse.
 */

/** A run of text, bold, code or plain. */
export interface Mark {
  bold?: boolean;
  code?: boolean;
  text: string;
}

const MARKS = /(\*\*[^*\n]+\*\*|`[^`\n]+`)/;

/** `text` cut into its marked and plain runs, in order. */
export function marksOf(text: string): Mark[] {
  return text
    .split(MARKS)
    .filter((part) => part !== "")
    .map((part) => {
      if (part.length > 4 && part.startsWith("**") && part.endsWith("**")) {
        return { bold: true, text: part.slice(2, -2) };
      }
      if (part.length > 2 && part.startsWith("`") && part.endsWith("`")) {
        return { code: true, text: part.slice(1, -1) };
      }
      return { text: part };
    });
}
