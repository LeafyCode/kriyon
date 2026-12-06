/**
 * Our relay's subscription, in words, as the desktop's settings and the
 * phone app both show it. Plain TypeScript with no imports, so the phone app
 * (mobile/app) reads this file rather than a copy.
 */

/** What the words need: whether the account is blocked, and its state. */
export interface SubscriptionFacts {
  blocked: boolean;
  /** Its paid-until time, as the API gives it; null when never subscribed. */
  paidUntil: string | null;
  /** `pending | active | past_due | canceled | expired`; null: never subscribed. */
  state: string | null;
}

function day(iso: string | null): string {
  if (iso === null) {
    return "";
  }
  const at = new Date(iso);
  return Number.isNaN(at.getTime()) ? iso : at.toLocaleDateString();
}

/** The subscription's state, in plain words. */
export function subscriptionWords(facts: SubscriptionFacts): string {
  if (facts.blocked) {
    return "Relay access is suspended for this account.";
  }
  switch (facts.state) {
    case null:
      return "No subscription yet.";
    case "pending":
      return "A first payment is waiting to be confirmed.";
    case "active":
      return `Active, renews automatically. Paid until ${day(facts.paidUntil)}.`;
    case "past_due":
      return "A renewal payment was declined. It is tried again for a few days.";
    case "canceled":
      return `Canceled. Paid time until ${day(facts.paidUntil)} still counts.`;
    case "expired":
      return "Expired: the renewal failed.";
    default:
      return "";
  }
}

/** What [`sameNameNote`] reads of a relay device. */
export interface NamedDevice {
  /** When it last fetched a pass, as the API gives it; null: never. */
  lastPassAt?: string | null;
  name: string;
}

function usedAgo(iso: string | null | undefined, nowMs: number): string {
  const at = iso ? Date.parse(iso) : Number.NaN;
  if (Number.isNaN(at)) {
    return "not used yet";
  }
  const minutes = Math.max(0, Math.floor((nowMs - at) / 60_000));
  if (minutes < 1) {
    return "used just now";
  }
  if (minutes < 60) {
    return `used ${minutes}m ago`;
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return `used ${hours}h ago`;
  }
  const days = Math.floor(hours / 24);
  return days === 1 ? "used 1 day ago" : `used ${days} days ago`;
}

/**
 * What tells a relay device apart from another with the same name (two
 * installs on one computer): when it last used the relay. Null when its
 * name is its own.
 */
export function sameNameNote(
  device: NamedDevice,
  devices: readonly NamedDevice[],
  nowMs: number
): string | null {
  const twins = devices.filter((other) => other.name === device.name);
  return twins.length > 1 ? usedAgo(device.lastPassAt, nowMs) : null;
}
