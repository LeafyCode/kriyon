/**
 * The terminal page's web view, shared by a session's live terminal and
 * its earlier output: one page (page.ts), its ref typed.
 */
import type { ComponentType, RefAttributes } from "react";
import { WebView, type WebViewProps } from "react-native-webview";
import { TERMINAL_PAGE } from "./page.generated.ts";

/** What the page's web view lets the app do. */
export interface PageHandle {
  injectJavaScript: (script: string) => void;
  reload: () => void;
}

/**
 * The web view, with its ref typed. react-native-webview 14 declares it a
 * function component without one, but it takes a ref, which is how
 * injectJavaScript is reached.
 */
export const Page = WebView as unknown as ComponentType<
  WebViewProps & RefAttributes<PageHandle>
>;

/** One source for every render, so the page is never loaded again by it. */
export const PAGE_SOURCE = { html: TERMINAL_PAGE };
