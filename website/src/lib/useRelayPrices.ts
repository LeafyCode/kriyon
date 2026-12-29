import { useCallback, useEffect, useState } from "react";
import { loadRelayPackages, type RelayPackage } from "./relay.ts";

/** How long the page waits for BisBig before saying the prices failed. */
export const PRICES_TIMEOUT_MS = 15_000;

/** The relay's price list as the page has it: on its way, here, or failed. */
export type RelayPrices =
  | { status: "loading" }
  | { status: "failed" }
  | { status: "ready"; packages: RelayPackage[] };

/**
 * Reads the relay's prices from BisBig once the page is open in a browser.
 * Never at build time or on a server: BisBig picks the currency from the
 * visitor's own connection. Starts as `loading`, which is also what the
 * prerendered page shows. No answer in [`PRICES_TIMEOUT_MS`] is a failure;
 * `retry` asks again after one.
 */
export function useRelayPrices(): { prices: RelayPrices; retry: () => void } {
  const [prices, setPrices] = useState<RelayPrices>({ status: "loading" });
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const abort = new AbortController();
    if (attempt > 0) {
      setPrices({ status: "loading" });
    }
    // Once ended (answered, too late, or left), nothing more changes it.
    const end = (outcome: RelayPrices | null) => {
      if (abort.signal.aborted) {
        return;
      }
      clearTimeout(timer);
      abort.abort();
      if (outcome) {
        setPrices(outcome);
      }
    };
    const timer = setTimeout(
      () => end({ status: "failed" }),
      PRICES_TIMEOUT_MS
    );
    loadRelayPackages(abort.signal).then(
      (packages) => end({ status: "ready", packages }),
      () => end({ status: "failed" })
    );
    return () => end(null);
  }, [attempt]);

  const retry = useCallback(() => setAttempt((n) => n + 1), []);
  return { prices, retry };
}
