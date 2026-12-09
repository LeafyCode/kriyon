import {
  RELAY_DEVICE_LIMIT,
  RELAY_PLANS,
  RELAY_REFUND_DAYS,
  relayBuyUrl,
  yearlySaving,
} from "../lib/relay.ts";
import { LEAFYCODE_NAME } from "../lib/site.ts";
import { ManSection } from "./ManSection.tsx";

const { personal, team } = RELAY_PLANS;

const WAYS = [
  {
    name: "Same network",
    what: "Direct, phone to computer. Nothing in between.",
    cost: "FREE",
  },
  {
    name: "Your own Tailscale",
    what: "Direct from anywhere, on a tailnet you already run. Free through Kriyon.",
    cost: "FREE",
  },
  {
    name: "Kriyon relay",
    what: "From anywhere, with no setup. The relay passes on encrypted bytes it can't read, and keeps no IP addresses.",
    cost: `$${personal.monthly}/MO · $${personal.yearly}/YR`,
    paid: true,
  },
] as const;

export function Remote() {
  return (
    <ManSection id="remote">
      <div className="split">
        <div className="split-text">
          <h3 className="slash-title">/remote</h3>
          <p className="remote-lede">
            Answer the session that needs you from your phone or another
            computer. It keeps running on your machine; the other device only
            sees it and types into it.
          </p>
          <p className="remote-lede remote-lede-2">
            Off until you turn it on. Paired in person, by a QR code and a
            six-digit code. Encrypted end to end between your two devices.
          </p>
        </div>
        <dl className="facts remote-facts">
          <dt>FROM</dt>
          <dd>Another Kriyon · iPhone · Android</dd>
          <dt>ROLES</dt>
          <dd>Viewer watches · Controller types</dd>
          <dt>PAIRING</dt>
          <dd>In person · QR + 6 digits</dd>
          <dt>REMOVE</dt>
          <dd>One click, cut off at once</dd>
          <dt>NEEDS</dt>
          <dd>This computer awake and online</dd>
          <dt>COST</dt>
          <dd className="tone-green">Free · the relay is optional</dd>
        </dl>
      </div>

      <div className="remote-block">
        <p className="remote-label" id="remote-ways">
          WAYS TO CONNECT · KRIYON PICKS THE BEST ONE THAT WORKS
        </p>
        <ol aria-label="Ways to connect" className="ways">
          {WAYS.map((way, i) => (
            <li
              className={"paid" in way ? "way way-paid" : "way"}
              key={way.name}
            >
              <span aria-hidden="true" className="way-index">
                [ {String(i + 1).padStart(2, "0")} ]
              </span>
              <span className="way-name">{way.name}</span>
              <span className="way-what">{way.what}</span>
              <span className="way-cost" data-cost="">
                {way.cost}
              </span>
            </li>
          ))}
        </ol>
      </div>

      <div className="remote-block">
        <p className="remote-label">
          THE RELAY · SOLD BY {LEAFYCODE_NAME.toUpperCase()} ON BISBIG
        </p>
        <div className="plans">
          <section aria-labelledby="plan-personal" className="plan">
            <div className="plan-head">
              <h4 className="plan-name" id="plan-personal">
                PERSONAL
              </h4>
              <span className="plan-tag tone-green">
                YEARLY · SAVE {yearlySaving(personal)}%
              </span>
            </div>
            <p className="plan-price">
              <span className="plan-amount">${personal.yearly}</span>
              <span className="plan-per">
                a year · or ${personal.monthly} a month
              </span>
            </p>
            <dl className="plan-facts">
              <dt>DEVICES</dt>
              <dd>Up to {RELAY_DEVICE_LIMIT}</dd>
              <dt>FOR</dt>
              <dd>One person, all their computers and phones</dd>
            </dl>
            <div className="plan-actions">
              <a
                className="btn-download"
                href={relayBuyUrl({ plan: "personal", interval: "yearly" })}
              >
                <span aria-hidden="true" className="btn-download-icon">
                  →
                </span>
                <span className="btn-download-label">
                  BUY YEARLY · ${personal.yearly}
                </span>
              </a>
              <a
                className="mono-link"
                href={relayBuyUrl({ plan: "personal", interval: "monthly" })}
              >
                MONTHLY · ${personal.monthly} ↗
              </a>
            </div>
          </section>

          <section aria-labelledby="plan-team" className="plan plan-team">
            <div className="plan-head">
              <h4 className="plan-name" id="plan-team">
                TEAMS
              </h4>
              <span className="plan-tag tone-amber">PER SEAT</span>
            </div>
            <p className="plan-price">
              <span className="plan-amount">${team.yearly}</span>
              <span className="plan-per">
                a seat a year · or ${team.monthly} a month
              </span>
            </p>
            <dl className="plan-facts">
              <dt>DEVICES</dt>
              <dd>Up to {RELAY_DEVICE_LIMIT} a person</dd>
              <dt>SEATS</dt>
              <dd>One bill · hand seats out, take them back</dd>
            </dl>
            <div className="plan-actions">
              <a
                className="btn-download"
                href={relayBuyUrl({ plan: "team", interval: "yearly" })}
              >
                <span aria-hidden="true" className="btn-download-icon">
                  →
                </span>
                <span className="btn-download-label">BUY FOR A TEAM</span>
              </a>
            </div>
          </section>
        </div>
        <p className="remote-fine">
          Paid on BisBig, {LEAFYCODE_NAME}'s platform: it takes the payment,
          sends the receipts and handles cancels and refunds. Full refund within{" "}
          {RELAY_REFUND_DAYS} days. Cancel any time: the relay keeps working to
          the end of what you paid. Prices in US dollars. Each link through the
          relay runs at up to about 200 KB/s, plenty for a terminal. Claude
          itself stays on your own plan with Anthropic.
        </p>
      </div>
    </ManSection>
  );
}
