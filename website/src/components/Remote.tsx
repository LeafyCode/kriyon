import {
  RELAY_REFUND_COVERS,
  RELAY_REFUND_DAYS,
  RELAY_SPEED,
} from "../lib/relay.ts";
import { LEAFYCODE_NAME } from "../lib/site.ts";
import { ManSection } from "./ManSection.tsx";
import { Ways } from "./Ways.tsx";

const WAYS_WORDS = {
  network: "Direct, phone to computer. Nothing in between.",
  tailscale:
    "Direct from anywhere, on a tailnet you already run. Free through Kriyon.",
  relay:
    "From anywhere, with no network of your own. The relay passes on encrypted bytes it can't read, and keeps no IP addresses.",
} as const;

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
          <dd>From this computer · cut off at once</dd>
          <dt>NEEDS</dt>
          <dd>This computer awake and online, Kriyon open</dd>
          <dt>COST</dt>
          <dd className="tone-green">Free · the relay is optional</dd>
        </dl>
      </div>

      <div className="remote-block">
        <p className="remote-label">
          WAYS TO CONNECT · KRIYON PICKS THE BEST ONE THAT WORKS
        </p>
        <Ways relayCost="PAID" words={WAYS_WORDS} />
      </div>

      <div className="remote-block">
        <p className="remote-label">
          THE RELAY · SOLD BY {LEAFYCODE_NAME.toUpperCase()} ON BISBIG
        </p>
        <div className="remote-relay">
          <p className="remote-lede">
            For mobile data, or a network you don't control. For one person or a
            team, paid by the month or the year.
          </p>
          <a className="btn-download" href="/relay">
            <span aria-hidden="true" className="btn-download-icon">
              →
            </span>
            <span className="btn-download-label">SEE RELAY PRICES</span>
          </a>
        </div>
        <p className="remote-fine">
          Paid on BisBig, {LEAFYCODE_NAME}'s platform: it takes the payment,
          sends the receipts and handles cancels and refunds. Full refund within{" "}
          {RELAY_REFUND_DAYS} days of {RELAY_REFUND_COVERS}. Cancel any time:
          the relay keeps working to the end of what you paid. Each link through
          the relay runs at up to about {RELAY_SPEED}, plenty for a terminal.
          Claude itself stays on your own plan with Anthropic.
        </p>
      </div>
    </ManSection>
  );
}
