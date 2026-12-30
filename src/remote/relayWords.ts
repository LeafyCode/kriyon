/**
 * Our relay's subscription, in words, as the desktop's settings and the
 * phone app both show it. Plain TypeScript with no imports, so the phone app
 * (mobile/app) reads this file rather than a copy.
 */

/** What the words need: whether the account is blocked, and its state. */
export interface SubscriptionFacts {
  blocked: boolean;
  /** A free trial, cancelled or not: nothing is paid, `paidUntil` is its end. */
  onTrial: boolean;
  /** Its paid-until time, as the API gives it; null with no seat, or not paid yet. */
  paidUntil: string | null;
  /**
   * `pending | active | past_due | canceled | expired`; null: no seat (never
   * subscribed, or a team took the seat back).
   */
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
      return "No subscription, and no seat from a team.";
    case "pending":
      return "A first payment is waiting to be confirmed.";
    case "active":
      return facts.onTrial
        ? `Free trial until ${day(facts.paidUntil)}.`
        : `Active, renews automatically. Paid until ${day(facts.paidUntil)}.`;
    case "past_due":
      // A declined renewal ends relay access until it is paid (the contract).
      return "A renewal payment was declined, so our relay can't be used until it is paid. It is tried again for a few days.";
    case "canceled":
      return `Canceled. ${facts.onTrial ? "Free trial" : "Paid time"} until ${day(facts.paidUntil)} still counts.`;
    case "expired":
      return "Ended: the renewal failed, or the paid time ran out after a cancel.";
    default:
      return "";
  }
}

/** How many devices the relay account uses, out of what its package allows. */
export interface DeviceFacts {
  /** The package's limit, from the API (never a fixed number); null: no limit. */
  deviceLimit: number | null;
  /** 30 new devices were added in the last day; an older API says nothing. */
  newDeviceLimitReached?: boolean;
  /** How many devices are registered now. */
  used: number;
}

/** The devices used, out of the package's limit when it has one. */
export function deviceCountWords(used: number, limit: number | null): string {
  if (limit === null) {
    return `${used} ${used === 1 ? "device" : "devices"}. Your package sets no limit.`;
  }
  return `${used} of ${limit} ${limit === 1 ? "device" : "devices"}.`;
}

/**
 * What stops a new device now, in the relay contract's words ("Show both
 * limits"): the package's limit reached, and the daily limit on new devices.
 * Each stands by itself; none when a device can be added.
 */
export function deviceLimitNotes(facts: DeviceFacts): string[] {
  const notes: string[] = [];
  const limit = facts.deviceLimit;
  if (limit !== null && facts.used >= limit) {
    notes.push(
      limit === 1
        ? "You've used the 1 device in your package. Remove it to add another. Need more than 1 device per person? Contact us."
        : `You've used all ${limit} devices in your package. Remove one to add another. Need more than ${limit} devices per person? Contact us.`
    );
  }
  if (facts.newDeviceLimitReached) {
    notes.push("You've added 30 devices today. Try again tomorrow.");
  }
  return notes;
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
