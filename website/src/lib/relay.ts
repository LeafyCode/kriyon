/* The Kriyon relay: its plans, and the links that buy one on BisBig, Leafy Code
   International's platform. The prices here are what the site shows; BisBig's
   own price list is what it charges, so change both together. */

export const BISBIG_PLATFORM_URL = "https://platform.bisbig.com";

export type RelayPlanId = "personal" | "team";
export type RelayInterval = "monthly" | "yearly";

export interface RelayPlan {
  /** US dollars a month: per person, or per seat for a team. */
  monthly: number;
  /** BisBig's package code for the plan. */
  package: string;
  /** US dollars a year, on the same terms. */
  yearly: number;
}

export const RELAY_PLANS: Record<RelayPlanId, RelayPlan> = {
  personal: { package: "relay", monthly: 5, yearly: 48 },
  team: { package: "relay_team", monthly: 6, yearly: 60 },
};

/** Devices one person can use the relay from, on either plan. */
export const RELAY_DEVICE_LIMIT = 10;

/** Days in which a payment is refunded in full. */
export const RELAY_REFUND_DAYS = 14;

/**
 * The link that opens BisBig's relay page with this plan already chosen
 * (BisBig's relay-pass contract, "Buying"). Choices survive its sign-in.
 */
export function relayBuyUrl(choice: {
  plan: RelayPlanId;
  interval: RelayInterval;
}): string {
  const params = new URLSearchParams({
    module: "kriyon_relay",
    package: RELAY_PLANS[choice.plan].package,
    interval: choice.interval,
  });
  if (choice.plan === "team") {
    params.set("for", "team");
  }
  return `${BISBIG_PLATFORM_URL}/subscriptions?${params}`;
}

/** How much a year saves over twelve months, in whole per cent. */
export function yearlySaving(plan: RelayPlan): number {
  return Math.round((1 - plan.yearly / (plan.monthly * 12)) * 100);
}
