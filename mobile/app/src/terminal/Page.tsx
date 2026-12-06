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
const WebPage = WebView as unknown as ComponentType<
  WebViewProps & RefAttributes<PageHandle>
>;

/** The page's own address: it is loaded from a string. */
const PAGE_URL = "about:blank";

/**
 * Every address goes to the page's own check below. An origin the web view
 * is told to refuse, it hands to the phone to open instead.
 */
const ANY_ORIGIN = ["*"];

/**
 * The terminal page's web view. It loads nothing but the page itself and
 * opens no window: whatever the output says, a tap never leaves the page.
 */
export function Page(
  props: Omit<
    WebViewProps,
    "onShouldStartLoadWithRequest" | "originWhitelist"
  > &
    RefAttributes<PageHandle>
) {
  return (
    <WebPage
      {...props}
      onShouldStartLoadWithRequest={({ url }) => url === PAGE_URL}
      originWhitelist={ANY_ORIGIN}
      setSupportMultipleWindows={false}
    />
  );
}

/** One source for every render, so the page is never loaded again by it. */
export const PAGE_SOURCE = { html: TERMINAL_PAGE };
