import { useRef, useState } from "react";
import {
  buyLabel,
  formatAmount,
  formatMoney,
  intervalsOnSale,
  monthsFreeYearly,
  packagesFor,
  RELAY_BUY_PAGE_URL,
  RELAY_REFUND_COVERS,
  RELAY_REFUND_DAYS,
  type RelayBuyer,
  type RelayInterval,
  type RelayPackage,
  relayBuyUrl,
  shownPrice,
  trialLength,
  yearlySavingCents,
} from "../lib/relay.ts";
import { LEAFYCODE_NAME } from "../lib/site.ts";
import type { RelayPrices } from "../lib/useRelayPrices.ts";

interface RelayPriceProps {
  onRetry: () => void;
  prices: RelayPrices;
}

/**
 * The relay's prices: who it is for, how often to pay, and one card for each
 * package BisBig has on sale. Every amount, limit and trial length on it is
 * BisBig's, read in the visitor's browser.
 */
export function RelayPrice({ onRetry, prices }: RelayPriceProps) {
  const [buyer, setBuyer] = useState<RelayBuyer>("me");
  const [chosen, setChosen] = useState<RelayInterval>("yearly");
  const statusRef = useRef<HTMLParagraphElement>(null);

  const shown =
    prices.status === "ready" ? packagesFor(prices.packages, buyer) : [];
  const intervals = intervalsOnSale(shown);
  const interval = intervals.includes(chosen)
    ? chosen
    : (intervals[0] ?? "monthly");
  const monthsFree = monthsFreeYearly(shown);

  return (
    <section aria-labelledby="price-name" className="relay-band" id="price">
      <div className="relay-band-inner">
        <h2 className="sr-only" id="price-name">
          Price
        </h2>
        <div className="relay-switches">
          <fieldset aria-label="Who it is for" className="seg">
            <SegOption on={buyer === "me"} onPick={() => setBuyer("me")}>
              Just me
            </SegOption>
            <SegOption on={buyer === "team"} onPick={() => setBuyer("team")}>
              My team
            </SegOption>
          </fieldset>
          {intervals.length > 1 ? (
            <fieldset aria-label="How often you pay" className="seg">
              <SegOption
                on={interval === "yearly"}
                onPick={() => setChosen("yearly")}
              >
                Pay yearly
                {monthsFree
                  ? ` · ${monthsFree} ${monthsFree === 1 ? "month" : "months"} free`
                  : ""}
              </SegOption>
              <SegOption
                on={interval === "monthly"}
                onPick={() => setChosen("monthly")}
              >
                Pay monthly
              </SegOption>
            </fieldset>
          ) : null}
        </div>

        <div className={shown.length > 0 ? "sr-only" : "relay-state"}>
          {/* Mounted in every state, so a screen reader hears each change,
              and it can hold the focus when TRY AGAIN goes away. */}
          <p
            className="relay-status"
            ref={statusRef}
            role="status"
            tabIndex={-1}
          >
            {statusLine(prices, shown.length, buyer)}
          </p>
          {prices.status === "loading" ? (
            <a className="mono-link relay-elsewhere" href={RELAY_BUY_PAGE_URL}>
              SEE THE PRICES ON BISBIG
            </a>
          ) : null}
          {prices.status === "failed" ? (
            <button
              className="relay-retry"
              onClick={() => {
                statusRef.current?.focus();
                onRetry();
              }}
              type="button"
            >
              TRY AGAIN
            </button>
          ) : null}
        </div>
        {shown.length > 0 ? (
          <div className="relay-cards">
            {shown.map((pkg) => (
              <RelayCard
                interval={interval}
                key={pkg.code}
                pkg={pkg}
                team={buyer === "team"}
              />
            ))}
          </div>
        ) : null}

        <p className="relay-fine">
          Paid by card: in rupees (LKR) if you are in Sri Lanka, in US dollars
          (USD) anywhere else. BisBig, {LEAFYCODE_NAME}'s own billing service,
          takes the payment.
        </p>
        <p className="relay-credit">
          <a href="https://db-ip.com" rel="noreferrer" target="_blank">
            IP Geolocation by DB-IP
          </a>
        </p>
      </div>
    </section>
  );
}

function SegOption({
  children,
  on,
  onPick,
}: {
  children: React.ReactNode;
  on: boolean;
  onPick: () => void;
}) {
  return (
    <button
      aria-pressed={on}
      className="seg-option"
      onClick={onPick}
      type="button"
    >
      {children}
    </button>
  );
}

/** Where the prices stand, in one line. */
function statusLine(
  prices: RelayPrices,
  shown: number,
  buyer: RelayBuyer
): string {
  if (prices.status === "loading") {
    return "Loading the prices…";
  }
  if (prices.status === "failed") {
    return "We couldn't load the prices just now. Please try again in a moment.";
  }
  if (shown > 0) {
    return "Prices loaded.";
  }
  return buyer === "me"
    ? "Kriyon relay isn't available for individuals right now."
    : "Kriyon relay isn't available for teams right now.";
}

/** The line under the price: what is charged, and what a year saves. */
function billedLine(
  pkg: RelayPackage,
  interval: RelayInterval,
  team: boolean
): string {
  if (interval === "monthly") {
    return team
      ? "Charged every month for the seats you choose."
      : "Charged every month until you cancel.";
  }
  const lines: string[] = [];
  const byMonth = shownPrice(pkg, interval)?.per === "month";
  if (byMonth && pkg.yearlyCents !== null) {
    const yearly = formatMoney(pkg.yearlyCents, pkg.currency);
    lines.push(
      team ? `${yearly} a seat, once a year.` : `${yearly} once a year.`
    );
  } else {
    lines.push(
      team ? "Charged once a year for each seat." : "Charged once a year."
    );
  }
  const saving = yearlySavingCents(pkg);
  if (saving !== null) {
    lines.push(
      `That is ${formatMoney(saving, pkg.currency)} less ${team ? "each " : ""}than paying monthly.`
    );
  }
  return lines.join(" ");
}

interface Cell {
  label: string;
  note: string;
  tone?: "tone-blue" | "tone-green" | "tone-amber";
  value: string;
}

function cellsFor(pkg: RelayPackage, team: boolean): Cell[] {
  const cells: Cell[] = [];
  if (pkg.devices !== undefined) {
    cells.push({
      label: "Devices",
      value: pkg.devices === null ? "No limit" : String(pkg.devices),
      note: "For each person. Computers and phones.",
    });
  }
  if (pkg.trialDays !== null) {
    cells.push({
      label: "Free trial",
      value: trialLength(pkg.trialDays),
      note: team
        ? "Once per team, person and card. The card is charged when it ends."
        : "Once per person and per card.",
      tone: "tone-green",
    });
  }
  cells.push({
    label: "Money back",
    value: `${RELAY_REFUND_DAYS} days`,
    note: `After ${RELAY_REFUND_COVERS}.`,
    tone: "tone-blue",
  });
  cells.push(
    team
      ? {
          label: "Billing",
          value: "One bill",
          note: "Hand out seats and choose who manages it.",
          tone: "tone-amber",
        }
      : {
          label: "Cancel",
          value: "Any time",
          note: "It works to the end of the time you paid for.",
          tone: "tone-amber",
        }
  );
  return cells;
}

function RelayCard({
  interval,
  pkg,
  team,
}: {
  interval: RelayInterval;
  pkg: RelayPackage;
  team: boolean;
}) {
  const price = shownPrice(pkg, interval);
  const titleId = `relay-${pkg.code}`;

  return (
    <article aria-labelledby={titleId} className="relay-card">
      <div className="relay-card-top">
        <div className="relay-card-offer">
          <h3 className="relay-card-name" id={titleId}>
            {pkg.name}
          </h3>
          {pkg.description ? (
            <p className="relay-card-what">{pkg.description}</p>
          ) : null}
          {price ? (
            <>
              <p className="relay-price">
                <span className="relay-price-code">{pkg.currency}</span>{" "}
                <span className="relay-price-amount">
                  {formatAmount(price.cents)}
                </span>{" "}
                <span className="relay-price-unit">
                  {team ? "a seat, " : ""}a {price.per}
                </span>
              </p>
              <p className="relay-billed">{billedLine(pkg, interval, team)}</p>
            </>
          ) : (
            <p className="relay-billed">Not sold {interval}.</p>
          )}
        </div>
        {price ? (
          <div className="relay-card-buy">
            <a
              className="btn-download relay-buy"
              href={relayBuyUrl({ code: pkg.code, interval, team })}
            >
              <span aria-hidden="true" className="btn-download-icon">
                ▸
              </span>
              <span className="btn-download-label">{buyLabel(pkg)}</span>
            </a>
            <p className="relay-card-note">
              {pkg.trialDays === null
                ? "You pay on BisBig, by card. Cancel any time: it keeps working to the end of the time you paid for."
                : `We save your card and charge nothing until day ${pkg.trialDays}. We email you before then. Cancel in time and you pay nothing.`}
            </p>
          </div>
        ) : null}
      </div>
      <dl className="relay-cells">
        {cellsFor(pkg, team).map((cell) => (
          <div className="relay-cell" key={cell.label}>
            <dt>{cell.label}</dt>
            <dd
              className={
                cell.tone ? `relay-cell-value ${cell.tone}` : "relay-cell-value"
              }
            >
              {cell.value}
            </dd>
            <dd className="relay-cell-note">{cell.note}</dd>
          </div>
        ))}
      </dl>
    </article>
  );
}
