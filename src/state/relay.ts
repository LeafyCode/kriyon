import { create } from "zustand";
import {
  type RelayAccount,
  type RelayView,
  relayAccount,
  relayCancelSignIn,
  relayOpenSignInPage,
  relayOpenSubscriptions,
  relayRemoveDevice,
  relaySetEnabled,
  relaySignIn,
  relaySignOut,
  relayThisDevice,
  relayView,
} from "../ipc/bridge.ts";
import { failureMessage } from "../ipc/failures.ts";
import { subscriptionWords } from "../remote/relayWords.ts";
import { CONSENT_LINES, FIREWALL_CONSENT_LINE } from "./remote.ts";

/**
 * The frontend's copy of our relay (the relay pass contract). Rust signs in,
 * keeps the pass and decides; this holds what it reported and the last
 * error, in the contract's words.
 */
interface RelayStore {
  /** The relay account's subscription and devices, while signed in. */
  account: RelayAccount | null;
  cancelSignIn: () => Promise<void>;
  /** Why the last command failed, if it did. */
  error: string | null;
  /** Read the relay, and the account when signed in. */
  load: () => Promise<void>;
  /** Open the sign-in in progress's page again. */
  openSignInPage: () => Promise<void>;
  /** Open the website's subscriptions page; until `watchUntil`, the
   * relay turns on by itself once the subscription starts. */
  openSubscriptions: () => Promise<void>;
  /** Signed in, off, not paid: read the account again, and turn the relay
   * on if a subscription started (back from the website). */
  recheck: () => Promise<void>;
  removeDevice: (deviceId: string) => Promise<void>;
  setOn: (on: boolean) => Promise<void>;
  /** Start a device sign-in; Rust opens the page and tells when it ends. */
  signIn: () => Promise<void>;
  signOut: () => Promise<void>;
  /** This computer's device key, to mark it in the account's devices. */
  thisDeviceKey: string | null;
  view: RelayView | null;
  /** Until when (ms) to keep rechecking after the person went to subscribe. */
  watchUntil: number | null;
}

/** How long after "Subscribe" the relay keeps checking for the payment. */
export const WATCH_SUBSCRIBE_MS = 10 * 60 * 1000;
/** How often it checks meanwhile. */
export const RECHECK_EVERY_MS = 15 * 1000;

export const useRelay = create<RelayStore>((set, get) => {
  /** Run `step`, keeping its failure as the store's error. */
  async function attempt(step: () => Promise<void>): Promise<void> {
    try {
      await step();
      set({ error: null });
    } catch (error) {
      set({ error: failureMessage(error) });
      // The refusal may have signed this computer out (its sign-in ran out,
      // or it was removed from the relay account, which ends its sign-in):
      // show the relay as Rust has it now.
      try {
        const view = await relayView();
        if (view) {
          set(view.signedIn ? { view } : { account: null, view });
        }
      } catch {
        // What is shown stays: the command's own error is already kept.
      }
    }
  }

  /** Read the account, and with it the relay when it reported a problem: the
   * account's reply may have ended that (a device was removed, the day moved
   * on). Every read of the account goes through here. */
  async function readStatus(): Promise<RelayAccount> {
    const account = await relayAccount();
    set({ account });
    if (get().view?.problem) {
      set({ view: await relayView() });
    }
    return account;
  }

  async function readAccount(): Promise<void> {
    const [, me] = await Promise.all([readStatus(), relayThisDevice()]);
    set({ thisDeviceKey: me.deviceKey });
  }

  return {
    account: null,
    cancelSignIn: () =>
      attempt(async () => {
        await relayCancelSignIn();
        set({ view: await relayView() });
      }),
    error: null,
    load: () =>
      attempt(async () => {
        const view = await relayView();
        // Never shown from before: only what this read gives.
        set({ account: null, view });
        if (view.available && view.signedIn) {
          await readAccount();
        }
      }),
    openSignInPage: () => attempt(() => relayOpenSignInPage()),
    openSubscriptions: () =>
      attempt(async () => {
        await relayOpenSubscriptions();
        set({ watchUntil: Date.now() + WATCH_SUBSCRIBE_MS });
      }),
    recheck: async () => {
      const { account, view } = get();
      if (!(view?.signedIn && !view.on) || (account && paid(account))) {
        return;
      }
      const turnOn = turnsOnOncePaid(account);
      await attempt(async () => {
        if (!paid(await readStatus())) {
          return;
        }
        set({ watchUntil: null });
        if (!turnOn) {
          return;
        }
        set({ view: await relaySetEnabled(true) });
        await readAccount();
      });
      // The contract: told to slow down, never ask again in a loop.
      if (get().view?.problemKind === "rateLimited") {
        set({ watchUntil: null });
      }
    },
    removeDevice: (deviceId) =>
      attempt(async () => {
        await relayRemoveDevice(deviceId);
        await readStatus();
      }),
    setOn: (on) =>
      attempt(async () => {
        const view = await relaySetEnabled(on);
        set({ view });
        // Turning on registers this device on the account.
        if (view.signedIn) {
          await readAccount();
        }
      }),
    signIn: () =>
      attempt(async () => {
        await relaySignIn();
        set({ view: await relayView() });
      }),
    signOut: () =>
      attempt(async () => {
        set({ account: null, view: await relaySignOut() });
      }),
    thisDeviceKey: null,
    view: null,
    watchUntil: null,
  };
});

/**
 * Whether the account's subscription gives passes now. A declined renewal
 * (`past_due`) doesn't: the relay contract ends access until it is paid.
 */
export function paid(account: RelayAccount): boolean {
  const state = account.subscription?.state;
  return !account.blocked && (state === "active" || state === "canceled");
}

/**
 * Whether the relay, off now, turns on by itself once `account` is paid. Off
 * with a declined renewal, the person turned it off: the payment going through
 * after all is no reason to turn it on again.
 */
export function turnsOnOncePaid(account: RelayAccount | null): boolean {
  return account?.subscription?.state !== "past_due";
}

/** Said on the consent screen while our relay is on. */
export const RELAY_CONSENT_LINE =
  "Through our relay, traffic passes a server that can't read it. It only joins devices signed in to the same relay account.";

/** What the consent screen says: the relay's line only while it is on, and
 * the firewall's where one asks (Windows). */
export function consentLines(
  relayOn: boolean,
  firewallAsks = false
): readonly string[] {
  return [
    ...CONSENT_LINES,
    ...(relayOn ? [RELAY_CONSENT_LINE] : []),
    ...(firewallAsks ? [FIREWALL_CONSENT_LINE] : []),
  ];
}

/** Both computers need the same account, or the relay can't join them. */
export const SAME_ACCOUNT_NOTE =
  "Sign in with the same account on both computers: our relay only joins devices of one account.";

/** The subscription's state, in plain words. */
export function subscriptionLine(account: RelayAccount): string {
  return subscriptionWords({
    blocked: account.blocked,
    paidUntil: account.subscription?.paidUntil ?? null,
    state: account.subscription?.state ?? null,
  });
}

/** The website button: subscribe while there is nothing to manage. */
export function subscribeLabel(account: RelayAccount | null): string {
  const state = account?.subscription?.state;
  return state === undefined || state === "expired"
    ? "Subscribe"
    : "Manage subscription";
}
