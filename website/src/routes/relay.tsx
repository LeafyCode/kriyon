import { createFileRoute } from "@tanstack/react-router";
import { useRef } from "react";
import { Footer } from "../components/Footer.tsx";
import { Nav } from "../components/Nav.tsx";
import {
  RelayNeed,
  RelayPrivate,
  RelayQuestions,
  RelaySetup,
} from "../components/RelayFacts.tsx";
import { RelayHero } from "../components/RelayHero.tsx";
import { RelayPrice } from "../components/RelayPrice.tsx";
import { leadOffer, lowestOffer } from "../lib/relay.ts";
import { RELAY_SECTIONS } from "../lib/sections.ts";
import { SITE_URL } from "../lib/site.ts";
import { useRelayPrices } from "../lib/useRelayPrices.ts";
import { useScrollReveals } from "../lib/useScrollReveals.ts";

/* No price in either: BisBig sets it per visitor, and these are the same for
   everyone. Title under 60 characters, description under 160. */
const TITLE = "Kriyon relay — answer Claude from anywhere";
const DESCRIPTION =
  "Claude stops to ask and you are away from your computer. Kriyon relay connects your phone to it over any network. For one person or a team.";
const PAGE_URL = `${SITE_URL}/relay`;

/**
 * The relay's pricing page. Prerendered without prices; they load from
 * BisBig in the visitor's browser (`useRelayPrices`).
 */
export const Route = createFileRoute("/relay")({
  head: () => ({
    meta: [
      { title: TITLE },
      { name: "description", content: DESCRIPTION },
      { property: "og:title", content: TITLE },
      { property: "og:description", content: DESCRIPTION },
      { property: "og:url", content: PAGE_URL },
      { name: "twitter:title", content: TITLE },
      { name: "twitter:description", content: DESCRIPTION },
    ],
    links: [{ rel: "canonical", href: PAGE_URL }],
  }),
  component: Relay,
});

function Relay() {
  const rootRef = useRef<HTMLDivElement>(null);
  useScrollReveals(rootRef);
  const { prices, retry } = useRelayPrices();
  const packages = prices.status === "ready" ? prices.packages : [];

  return (
    <div className="page" ref={rootRef}>
      <a className="skip-link" href="#main">
        Skip to content
      </a>
      <Nav brandHref="/" sections={RELAY_SECTIONS} />
      <main id="main">
        <RelayHero offer={leadOffer(packages)} />
        <RelayPrice onRetry={retry} prices={prices} />
        <RelayNeed offer={lowestOffer(packages)} />
        <RelayPrivate />
        <RelaySetup />
        <RelayQuestions />
      </main>
      <Footer />
    </div>
  );
}
