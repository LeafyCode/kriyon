import { useCallback, useEffect, useState } from "react";
import { loadRelayPackages, type RelayPackage } from "./relay.ts";

/** The relay's price list as the page has it: on its way, here, or failed. */
export type RelayPrices =
  | { status: "loading" }
  | { status: "failed" }
  | { status: "ready"; packages: RelayPackage[] };

/**
 * Reads the relay's prices from BisBig once the page is open in a browser.
 * Never at build time or on a server: BisBig picks the currency from the
 * visitor's own connection. Starts as `loading`, which is also what the
 * prerendered page shows. `retry` asks again after a failure.
 */
export function useRelayPrices(): { prices: RelayPrices; retry: () => void } {
  const [prices, setPrices] = useState<RelayPrices>({ status: "loading" });
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const abort = new AbortController();
    if (attempt > 0) {
      setPrices({ status: "loading" });
    }
    loadRelayPackages(abort.signal).then(
      (packages) => {
        if (!abort.signal.aborted) {
          setPrices({ status: "ready", packages });
        }
      },
      () => {
        if (!abort.signal.aborted) {
          setPrices({ status: "failed" });
        }
      }
    );
    return () => abort.abort();
  }, [attempt]);

  const retry = useCallback(() => setAttempt((n) => n + 1), []);
  return { prices, retry };
}
