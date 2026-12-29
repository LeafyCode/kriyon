/**
 * Our relay on the phone, as Rust reports it: device sign-in in the phone's
 * browser, the relay on or off, and the account's status. The phone has no
 * buy button (Apple's rules): subscriptions are managed on the computer.
 */
import { Linking } from "react-native";
import { create } from "zustand";
import {
  KriyonNative,
  type PhoneRelay,
  type RelayAccount,
  type SharedSignIn,
} from "../../modules/kriyon-native/index.ts";
import { wordsOf } from "./words.ts";

/** A whole https address, its host in plain sight: no user name before it
 * (`bisbig.test@elsewhere` is elsewhere), nothing a browser might read as
 * one. */
const HTTPS = /^https:\/\/[^\s/?#@\\]+(?:[/?#]\S*)?$/i;

/**
 * Open `url` in the phone's browser, only if it is an https page: the phone
 * hands any other kind (`intent:`, `file:`, `javascript:`) to whatever app
 * takes it. Resolves to whether it opened.
 */
export function openHttps(url: string): Promise<boolean> {
  if (!HTTPS.test(url)) {
    return Promise.resolve(false);
  }
  return Linking.openURL(url).then(
    () => true,
    () => false
  );
}

interface RelayStore {
  account: RelayAccount | null;
  /** Stop the sign-in in progress. */
  cancelSignIn: () => Promise<void>;
  /** Why the last call failed, in Rust's words. */
  error: string | null;
  /** Read the relay, and the account while signed in. */
  load: () => Promise<void>;
  /** Open the page of the sign-in in progress again. */
  openSignInPage: () => Promise<void>;
  setOn: (on: boolean) => Promise<void>;
  /** Start a device sign-in: show the code, open the page, wait. */
  signIn: () => Promise<void>;
  /**
   * Sign in through paired computer `hostId` (named `hostName`): the person
   * says yes there, no browser here (ADR-0067).
   */
  signInThrough: (hostId: string, hostName: string) => Promise<void>;
  signOut: () => Promise<void>;
  /** The computer a sign-in through it waits on, by name. */
  through: string | null;
  view: PhoneRelay | null;
}

export const useRelay = create<RelayStore>((set, get) => {
  /** Read the account again while signed in; the old one stays until then. */
  async function readAccount(): Promise<void> {
    if (get().view?.signedIn) {
      set({ account: await KriyonNative.relayAccount() });
      // The account just read may have ended a limit Rust still reported
      // (a device was removed, the day moved on).
      if (get().view?.problem) {
        set({ view: await KriyonNative.relay() });
      }
    } else {
      set({ account: null });
    }
  }

  async function attempt(step: () => Promise<void>): Promise<void> {
    try {
      await step();
      set({ error: null });
    } catch (error) {
      set({ error: wordsOf(error) });
      // The refusal may have signed this phone out (its sign-in ran out, or
      // it was removed from the relay account, which ends its sign-in): show
      // the relay as Rust has it now.
      try {
        const view = await KriyonNative.relay();
        if (view) {
          set({ view });
          if (!view.signedIn) {
            set({ account: null });
          }
        }
      } catch {
        // What is shown stays: the call's own error is already kept.
      }
    }
  }

  /** Open a sign-in's page, saying so when it couldn't be opened. */
  async function openPage(page: string): Promise<void> {
    const opened = await openHttps(page);
    set({
      error: opened
        ? null
        : "The sign-in page couldn't be opened. Cancel, then sign in again.",
    });
  }

  /** Read the relay until the sign-in in progress shows its code (a few
   * tries, half a second apart), so the waiting screen can show it. */
  async function showCodeWhenStarted(triesLeft = 10): Promise<void> {
    if (triesLeft === 0 || !get().through) {
      return;
    }
    const view = await KriyonNative.relay();
    if (view.signIn) {
      set({ view });
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 500));
    await showCodeWhenStarted(triesLeft - 1);
  }

  return {
    account: null,
    cancelSignIn: () =>
      attempt(async () => {
        await KriyonNative.relayCancelSignIn();
        set({ view: await KriyonNative.relay() });
      }),
    error: null,
    load: () =>
      attempt(async () => {
        set({ view: await KriyonNative.relay() });
        await readAccount();
      }),
    openSignInPage: async () => {
      const page = get().view?.signIn?.verificationUriComplete;
      if (page) {
        await openPage(page);
      }
    },
    setOn: (on) =>
      attempt(async () => {
        set({ view: await KriyonNative.relaySetOn(on) });
        // Turning on registers this phone on the account.
        await readAccount();
      }),
    signIn: () =>
      attempt(async () => {
        const signIn = await KriyonNative.relaySignIn();
        const { view } = get();
        if (view) {
          set({ view: { ...view, signIn } });
        }
        await openPage(signIn.verificationUriComplete);
        await KriyonNative.relayWaitSignIn();
        await get().load();
      }),
    signInThrough: async (hostId, hostName) => {
      set({ error: null, through: hostName });
      try {
        const asking = KriyonNative.relaySignInThrough(hostId);
        // The computer shows this phone's code to check: show it here too,
        // once Rust has started the sign-in.
        showCodeWhenStarted().catch(() => undefined);
        const ended = await asking;
        await get().load();
        set({ error: sharedWords(ended, hostName) });
      } catch (error) {
        set({ error: wordsOf(error) });
      } finally {
        set({ through: null });
      }
    },
    signOut: () =>
      attempt(async () => {
        set({ account: null, view: await KriyonNative.relaySignOut() });
      }),
    through: null,
    view: null,
  };
});

/** What the phone says after a sign-in through `host`; none when signed in. */
export function sharedWords(ended: SharedSignIn, host: string): string | null {
  switch (ended) {
    case "signedIn":
      return null;
    case "declined":
      return `Not signed in: it was turned down on ${host}.`;
    case "computerSignedOut":
      return `${host} isn't signed in to our relay. Set it up there first, or use the browser.`;
    default:
      return `${host} couldn't sign this phone in. Use the browser instead.`;
  }
}
