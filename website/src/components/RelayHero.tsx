import {
  priceInWords,
  type RelayOffer,
  relayBuyUrl,
  trialLength,
} from "../lib/relay.ts";

/** The headline, as one sentence for tests and the page title to share. */
export const RELAY_HEADLINE = "Walk away. Keep answering.";

/** What follows the button: the price after a trial, or the price itself. */
function priceLine(offer: RelayOffer): string {
  const price = priceInWords(offer.price, offer.pkg.currency);
  const paid =
    offer.interval === "yearly" && offer.price.per === "month"
      ? `${price}, paid yearly`
      : price;
  return offer.pkg.trialDays === null ? `${paid}.` : `Then ${paid}.`;
}

interface RelayHeroProps {
  /** The offer to lead with; `null` until BisBig's prices are in, or if none. */
  offer: RelayOffer | null;
}

export function RelayHero({ offer }: RelayHeroProps) {
  return (
    <header className="hero" id="top">
      <div className="hero-inner">
        <h1 className="hero-title">
          <span className="rise">
            <span className="hero-title-lead">Walk away.</span>
          </span>{" "}
          <span className="rise">
            <span className="hero-title-second tone-blue">Keep answering.</span>
          </span>
        </h1>

        <div className="hero-body">
          <div className="relay-scene">
            <div
              aria-label="On the computer, Claude asks whether to run a migration on staging."
              className="relay-term"
              role="img"
            >
              <p className="relay-term-head">YOUR COMPUTER, AT HOME</p>
              <div className="relay-term-lines">
                <p className="relay-term-dim">
                  &gt; move orders to the new schema
                </p>
                <p>Migration written. Tests pass.</p>
                <p className="relay-term-ask">Run it on staging now?</p>
                <p className="relay-term-dim">1. Yes, run it</p>
                <p className="relay-term-dim">2. No, show me the SQL first</p>
              </div>
            </div>
            <div
              aria-label="On the phone, the same question with two answers to tap."
              className="relay-phone"
              role="img"
            >
              <p className="relay-phone-head">
                <b>orders-api</b>
                <span className="relay-phone-state tone-amber">Asking</span>
              </p>
              <p className="relay-phone-via">Through the relay</p>
              <p className="relay-phone-ask">Run it on staging now?</p>
              <p className="relay-phone-yes">Yes, run it</p>
              <p className="relay-phone-no">No, show me the SQL</p>
            </div>
          </div>

          <div className="hero-aside">
            <p className="lede">
              <b>Claude stops to ask. You are on a bus.</b> Kriyon relay
              connects your phone to the computer Claude is running on, over
              mobile data or someone else's Wi‑Fi.
            </p>
            <div className="cta-row">
              {offer ? (
                <a
                  className="btn-download relay-cta"
                  href={relayBuyUrl({
                    code: offer.pkg.code,
                    interval: offer.interval,
                    team: false,
                  })}
                >
                  <span aria-hidden="true" className="btn-download-icon">
                    ▸
                  </span>
                  <span className="btn-download-label">
                    {offer.pkg.trialDays === null
                      ? "GET KRIYON RELAY"
                      : `START ${trialLength(offer.pkg.trialDays).toUpperCase()} FREE`}
                  </span>
                </a>
              ) : (
                <a className="btn-download relay-cta" href="#price">
                  <span aria-hidden="true" className="btn-download-icon">
                    ↓
                  </span>
                  <span className="btn-download-label">SEE THE PRICE</span>
                </a>
              )}
            </div>
            <p className="relay-then">
              {offer ? `${priceLine(offer)} ` : ""}Kriyon itself stays free.
            </p>
          </div>
        </div>
      </div>
    </header>
  );
}
