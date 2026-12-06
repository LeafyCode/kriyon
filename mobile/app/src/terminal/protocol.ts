/** What the terminal page tells the app (see page.ts). */
import type { ScreenNote } from "../../../../src/remote/remoteScreen.ts";

export type PageMessage =
  | { type: "ready" }
  /** Earlier output given to `history` is drawn and scrolled to its end. */
  | { type: "drawn" }
  | { note: ScreenNote; type: "note" }
  /** Whole rows free above the computer's screen, for earlier output. */
  | { rows: number; type: "room" }
  /** The phone's own terminal size: the cells that fit its view. */
  | { cols: number; rows: number; type: "size" };

/** A message from the page, or `null` for anything else. */
export function readPageMessage(text: string): PageMessage | null {
  try {
    const message = JSON.parse(text) as PageMessage;
    switch (message?.type) {
      case "drawn":
      case "ready":
        return message;
      case "note":
        return message.note ? message : null;
      case "room":
        return Number.isInteger(message.rows) ? message : null;
      case "size":
        return Number.isInteger(message.cols) && Number.isInteger(message.rows)
          ? message
          : null;
      default:
        return null;
    }
  } catch {
    return null;
  }
}
