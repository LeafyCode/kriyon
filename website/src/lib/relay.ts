/* The Kriyon relay's price list and buy links. BisBig, Leafy Code
   International's billing service, owns both: the page asks its API for the
   prices in the visitor's own browser, so BisBig can answer in rupees to a
   visitor in Sri Lanka and in dollars to anyone else. No price, limit or
   trial length is written in this site. */

/** BisBig's API and website. A build can point at staging or a local one. */
export const BISBIG_API_URL: string =
  import.meta.env.VITE_BISBIG_API_URL ?? "https://api.bisbig.com";
export const BISBIG_PLATFORM_URL: string =
  import.meta.env.VITE_BISBIG_PLATFORM_URL ?? "https://platform.bisbig.com";

/** BisBig's legal pages, which cover every relay purchase. */
export const BISBIG_LEGAL = [
  { label: "Terms", href: `${BISBIG_PLATFORM_URL}/legal/terms` },
  { label: "Refunds", href: `${BISBIG_PLATFORM_URL}/legal/refunds` },
  { label: "Billing", href: `${BISBIG_PLATFORM_URL}/legal/billing` },
  { label: "Privacy", href: `${BISBIG_PLATFORM_URL}/legal/privacy` },
] as const;

export const RELAY_SUPPORT_EMAIL = "support@bisbig.com";

/** BisBig's refund rule: the days, and the payments it covers in full. A
    monthly renewal is not one of them. */
export const RELAY_REFUND_DAYS = 14;
export const RELAY_REFUND_COVERS = "your first payment or a yearly renewal";

/** The relay's speed cap on each link, and what passes before it applies (the
    relay pass contract, "Limits"). */
export const RELAY_SPEED = "200 KB a second";
export const RELAY_BURST = "2 MB";

const RELAY_MODULE = "kriyon_relay";
const HOME_TIME_ZONE = "Asia/Colombo";
const HOME_COUNTRY = "LK";
const CURRENCY_CODE_RE = /^[A-Z]{3}$/;

export type RelayInterval = "monthly" | "yearly";
export type RelayBuyer = "me" | "team";
type RelayAudience = "personal" | "team" | "any";

/** One package on sale, as much of BisBig's reply as the page shows. */
export interface RelayPackage {
  audience: RelayAudience;
  /** BisBig's code for the package: what a buy link names. */
  code: string;
  /** ISO code of the currency both prices are in. */
  currency: string;
  description: string | null;
  /** Devices one person may use: `null` no limit, `undefined` not said. */
  devices?: number | null;
  /** In the currency's cents; `null` when not sold monthly. */
  monthlyCents: number | null;
  name: string;
  /** Length of the free trial; `null` when there is none. */
  trialDays: number | null;
  /** In the currency's cents; `null` when not sold yearly. */
  yearlyCents: number | null;
}

/**
 * The address of the price list. A device on Sri Lankan time asks for Sri
 * Lanka's prices; everyone else lets BisBig decide from the connection.
 */
export function relayPricesUrl(
  timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone
): string {
  const url = `${BISBIG_API_URL}/api/v1/billing/${RELAY_MODULE}/packages`;
  return timeZone === HOME_TIME_ZONE ? `${url}?country=${HOME_COUNTRY}` : url;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/** A price in cents, `null` for not sold, or `undefined` for unreadable. */
function readCents(value: unknown): number | null | undefined {
  if (value === null) {
    return null;
  }
  return typeof value === "number" && Number.isInteger(value) && value >= 0
    ? value
    : undefined;
}

function readAudience(value: unknown): RelayAudience | undefined {
  return value === "personal" || value === "team" || value === "any"
    ? value
    : undefined;
}

function readPackage(value: unknown): RelayPackage | null {
  if (!isRecord(value)) {
    return null;
  }
  const { code, name, currency, description, trialDays } = value;
  const audience = readAudience(value.audience);
  const monthlyCents = readCents(value.monthlyCents);
  const yearlyCents = readCents(value.yearlyCents);
  if (
    typeof code !== "string" ||
    code === "" ||
    typeof name !== "string" ||
    typeof currency !== "string" ||
    !CURRENCY_CODE_RE.test(currency) ||
    audience === undefined ||
    monthlyCents === undefined ||
    yearlyCents === undefined
  ) {
    return null;
  }
  const pkg: RelayPackage = {
    audience,
    code,
    currency,
    description: typeof description === "string" ? description : null,
    monthlyCents,
    name,
    trialDays:
      typeof trialDays === "number" &&
      Number.isInteger(trialDays) &&
      trialDays > 0
        ? trialDays
        : null,
    yearlyCents,
  };
  const devices = isRecord(value.limits) ? value.limits.devices : undefined;
  if (devices === null || (typeof devices === "number" && devices >= 0)) {
    pkg.devices = devices;
  }
  return pkg;
}

/**
 * The packages in BisBig's reply (`{ data: [...] }`). The reply comes from
 * another site, so every field is checked: a package the page can't read is
 * left out instead of shown with a guessed price. Throws when the reply is
 * not a price list at all, or has packages and none can be read: only an
 * empty list means the relay isn't on sale.
 */
export function parsePackages(body: unknown): RelayPackage[] {
  if (!(isRecord(body) && Array.isArray(body.data))) {
    throw new Error("BisBig's reply is not a price list");
  }
  const packages = body.data.flatMap((one) => readPackage(one) ?? []);
  if (packages.length === 0 && body.data.length > 0) {
    throw new Error("No package in BisBig's reply can be read");
  }
  return packages;
}

/**
 * The price list, read in the visitor's browser. Sent with no cookies and no
 * headers of its own, which is all BisBig's public price route allows.
 */
export async function loadRelayPackages(
  signal?: AbortSignal
): Promise<RelayPackage[]> {
  const reply = await fetch(relayPricesUrl(), { signal });
  if (!reply.ok) {
    throw new Error(`BisBig answered ${reply.status}`);
  }
  return parsePackages(await reply.json());
}

/** A person sees personal packages, a team sees team ones; both see "any". */
export function packagesFor(
  packages: RelayPackage[],
  buyer: RelayBuyer
): RelayPackage[] {
  const audience = buyer === "me" ? "personal" : "team";
  return packages.filter(
    (p) => p.audience === audience || p.audience === "any"
  );
}

export function priceFor(
  pkg: RelayPackage,
  interval: RelayInterval
): number | null {
  return interval === "monthly" ? pkg.monthlyCents : pkg.yearlyCents;
}

/** The intervals at least one of these packages is sold for, monthly first. */
export function intervalsOnSale(packages: RelayPackage[]): RelayInterval[] {
  const intervals: RelayInterval[] = [];
  if (packages.some((p) => p.monthlyCents !== null)) {
    intervals.push("monthly");
  }
  if (packages.some((p) => p.yearlyCents !== null)) {
    intervals.push("yearly");
  }
  return intervals;
}

/**
 * Whole months saved by paying yearly, when it is the same for every package
 * sold both ways; `null` when they differ or nothing is saved. Part of a
 * month is not counted: 2.4 months saved is "2 months free", never 3.
 */
export function monthsFreeYearly(packages: RelayPackage[]): number | null {
  const saved = new Set<number>();
  for (const p of packages) {
    if (p.monthlyCents && p.yearlyCents !== null) {
      saved.add(
        Math.floor((12 * p.monthlyCents - p.yearlyCents) / p.monthlyCents)
      );
    }
  }
  const [only] = [...saved];
  return saved.size === 1 && only !== undefined && only > 0 ? only : null;
}

/** What a year costs less than twelve months, in cents; `null` if nothing. */
export function yearlySavingCents(pkg: RelayPackage): number | null {
  if (pkg.monthlyCents === null || pkg.yearlyCents === null) {
    return null;
  }
  const saving = 12 * pkg.monthlyCents - pkg.yearlyCents;
  return saving > 0 ? saving : null;
}

export interface ShownPrice {
  cents: number;
  per: "month" | "year";
}

/**
 * The price to show large. A yearly price reads by the month only when it
 * divides into twelve exactly; otherwise it shows the amount charged, so the
 * page never prints a rounded figure nobody pays. `null` when not sold.
 */
export function shownPrice(
  pkg: RelayPackage,
  interval: RelayInterval
): ShownPrice | null {
  const cents = priceFor(pkg, interval);
  if (cents === null) {
    return null;
  }
  if (interval === "monthly") {
    return { cents, per: "month" };
  }
  return cents % 12 === 0
    ? { cents: cents / 12, per: "month" }
    : { cents, per: "year" };
}

export interface RelayOffer {
  interval: RelayInterval;
  pkg: RelayPackage;
  price: ShownPrice;
}

/**
 * The offer the page leads with outside the price card: the first package
 * for one person, yearly when it is sold that way. `null` when none is.
 */
export function leadOffer(packages: RelayPackage[]): RelayOffer | null {
  for (const pkg of packagesFor(packages, "me")) {
    for (const interval of ["yearly", "monthly"] as const) {
      const price = shownPrice(pkg, interval);
      if (price) {
        return { interval, pkg, price };
      }
    }
  }
  return null;
}

/**
 * The smallest price one person can pay as the page shows it, for a "from"
 * price. `null` when nothing is on sale to one person. BisBig answers a
 * visitor in one currency, so the amounts compare.
 */
export function lowestOffer(packages: RelayPackage[]): RelayOffer | null {
  let lowest: RelayOffer | null = null;
  for (const pkg of packagesFor(packages, "me")) {
    for (const interval of ["yearly", "monthly"] as const) {
      const price = shownPrice(pkg, interval);
      if (price && (lowest === null || price.cents < lowest.price.cents)) {
        lowest = { interval, pkg, price };
      }
    }
  }
  return lowest;
}

const AMOUNT = new Intl.NumberFormat("en-US", {
  maximumFractionDigits: 2,
  minimumFractionDigits: 2,
});

/** Cents as a number with two decimals: "9,800.00". */
export function formatAmount(cents: number): string {
  return AMOUNT.format(cents / 100);
}

/**
 * An amount with its currency's code, "USD 5.00" or "LKR 9,800.00", joined
 * by a no-break space. Never a symbol: "$" and "Rs" each belong to several
 * currencies, and the relay is sold in more than one.
 */
export function formatMoney(cents: number, currency: string): string {
  return `${currency}\u00a0${formatAmount(cents)}`;
}

/** BisBig's sign-up page, returning to its buy page with these choices made
    (the relay pass contract in docs/superpowers/specs, "Buying"). BisBig
    forwards someone who is already signed in. */
function signUpUrl(buyPage: URLSearchParams): string {
  const redirect = encodeURIComponent(`/subscriptions?${buyPage}`);
  return `${BISBIG_PLATFORM_URL}/sign-up?redirect=${redirect}`;
}

/** BisBig's own buy page for the relay, with nothing chosen yet. */
export const RELAY_BUY_PAGE_URL = signUpUrl(
  new URLSearchParams({ module: RELAY_MODULE })
);

/** The link behind a buy button: BisBig's buy page with this choice made. */
export function relayBuyUrl(choice: {
  code: string;
  interval: RelayInterval;
  team: boolean;
}): string {
  const buyPage = new URLSearchParams({
    module: RELAY_MODULE,
    package: choice.code,
    interval: choice.interval,
  });
  if (choice.team) {
    buyPage.set("for", "team");
  }
  return signUpUrl(buyPage);
}

/** What a package's buy button says: its free trial, or its name. */
export function buyLabel(pkg: RelayPackage): string {
  return pkg.trialDays === null
    ? `GET ${pkg.name.toUpperCase()}`
    : `START ${trialLength(pkg.trialDays).toUpperCase()} FREE`;
}

/** A shown price as a phrase: "USD 4.00 a month". */
export function priceInWords(price: ShownPrice, currency: string): string {
  return `${formatMoney(price.cents, currency)} a ${price.per}`;
}

/** A trial's length in words: "14 days", "1 day". */
export function trialLength(days: number): string {
  return `${days} ${days === 1 ? "day" : "days"}`;
}
