/**
 * Our relay (paid), inside Remote access: device sign-in, the switch, the
 * subscription from the relay account, and its devices. Hidden in a build
 * without a relay. A thin view over `state/relay.ts`; Rust signs in, keeps
 * the pass and decides.
 */
import { type CSSProperties, useEffect, useState } from "react";
import {
  onRelayChanged,
  type RelayAccount,
  type RelayDevice,
} from "../ipc/bridge.ts";
import {
  deviceCountWords,
  deviceLimitNotes,
  sameNameNote,
} from "../remote/relayWords.ts";
import {
  paid,
  RECHECK_EVERY_MS,
  SAME_ACCOUNT_NOTE,
  subscribeLabel,
  subscriptionLine,
  turnsOnOncePaid,
  useRelay,
} from "../state/relay.ts";
import { button } from "../theme/recipes.ts";
import { tokens } from "../theme/tokens.ts";
import { ConfirmDialog } from "../ui/ConfirmDialog.tsx";
import { copyText } from "../ui/copyText.ts";
import { Switch } from "../ui/Switch.tsx";
import {
  errorTextStyle,
  rowHintStyle,
  rowStyle,
  SettingGroup,
  SettingRow,
} from "./SettingParts.tsx";

const blockStyle: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: tokens.space.md,
  // A settings row's own padding: the block sits in the same card.
  padding: rowStyle.padding,
};

const actionsStyle: CSSProperties = {
  alignItems: "center",
  display: "flex",
  flexWrap: "wrap",
  gap: tokens.space.sm,
};

const userCodeStyle: CSSProperties = {
  color: tokens.color.ink.bright,
  fontFamily: tokens.font.mono,
  fontSize: "18px",
  letterSpacing: "0.15em",
};

const monoStyle: CSSProperties = {
  fontFamily: tokens.font.mono,
};

/** A line of its own under a row's hint. */
const hintLineStyle: CSSProperties = {
  display: "block",
};

/** Signed out: one action sets the relay up (sign in, register, turn on),
 * or the code while the browser waits for the person. */
function SignInBlock() {
  const signIn = useRelay((state) => state.view?.signIn ?? null);
  const expired = useRelay(
    (state) => state.view?.problemKind === "signInExpired"
  );
  const { cancelSignIn, openSignInPage, signIn: start } = useRelay.getState();
  if (signIn) {
    return (
      <div style={blockStyle}>
        <span style={rowHintStyle}>
          Your browser opened the sign-in page. Check it shows this code, then
          approve. Kriyon turns the relay on when you're done.
        </span>
        <span style={userCodeStyle}>{signIn.userCode}</span>
        <span style={rowHintStyle}>
          No browser? Go to{" "}
          <span style={monoStyle}>{signIn.verificationUri}</span> and type the
          code.
        </span>
        <div style={actionsStyle}>
          <button
            className="kr-hover-surface"
            onClick={() => copyText(signIn.userCode, "code")}
            style={button("secondary")}
            type="button"
          >
            Copy code
          </button>
          <button
            className="kr-hover-surface"
            onClick={() => {
              openSignInPage().catch(() => undefined);
            }}
            style={button("secondary")}
            type="button"
          >
            Open the page again
          </button>
          <button
            className="kr-hover-surface"
            onClick={() => {
              cancelSignIn().catch(() => undefined);
            }}
            style={button("ghost")}
            type="button"
          >
            Cancel
          </button>
        </div>
      </div>
    );
  }
  return (
    <div style={blockStyle}>
      <span style={rowHintStyle}>
        When no direct path works, devices can reach this computer through our
        relay. It needs a subscription. Sign in to BisBig in your browser (or
        make an account there); Kriyon does the rest.
      </span>
      <span style={rowHintStyle}>{SAME_ACCOUNT_NOTE}</span>
      <div style={actionsStyle}>
        <button
          className="kr-hover-accent"
          onClick={() => {
            start().catch(() => undefined);
          }}
          style={button("primary")}
          type="button"
        >
          {expired ? "Get a new code" : "Set up our relay"}
        </button>
      </div>
    </div>
  );
}

/** Back from the website: check the account on focus, and every
 * [`RECHECK_EVERY_MS`] while the person was sent to subscribe. */
function useRecheckAfterSubscribing() {
  const watchUntil = useRelay((state) => state.watchUntil);
  useEffect(() => {
    const recheck = () => {
      useRelay
        .getState()
        .recheck()
        .catch(() => undefined);
    };
    window.addEventListener("focus", recheck);
    const timer =
      watchUntil === null
        ? null
        : setInterval(() => {
            if (Date.now() > watchUntil) {
              useRelay.setState({ watchUntil: null });
              return;
            }
            recheck();
          }, RECHECK_EVERY_MS);
    return () => {
      window.removeEventListener("focus", recheck);
      if (timer !== null) {
        clearInterval(timer);
      }
    };
  }, [watchUntil]);
}

/** The relay account's devices, this computer marked. */
function RelayDevices() {
  const account = useRelay((state) => state.account);
  const mine = useRelay((state) => state.thisDeviceKey);
  const [removing, setRemoving] = useState<RelayDevice | null>(null);
  const { removeDevice } = useRelay.getState();
  if (!account) {
    return null;
  }
  // Two of one name (an old install on the same computer) say when each
  // last used the relay, so the right one is removed.
  const now = Date.now();
  // The package's limit and the daily limit on new devices, each in its own
  // words (the relay contract: "Show both limits").
  const limitNotes = deviceLimitNotes({
    deviceLimit: account.deviceLimit,
    newDeviceLimitReached: account.newDeviceLimitReached,
    used: account.devices.length,
  });
  return (
    <>
      {account.devices.map((device) => {
        const note = sameNameNote(device, account.devices, now);
        return (
          <SettingRow
            control={
              <button
                aria-label={`Remove ${device.name}${note ? `, ${note}` : ""}`}
                className="kr-hover-surface"
                onClick={() => setRemoving(device)}
                style={button("ghost", "sm")}
                type="button"
              >
                Remove
              </button>
            }
            hint={`${device.name}${device.deviceKey === mine ? " (this computer)" : ""}, ${device.platform}${note ? `, ${note}` : ""}.`}
            key={device.deviceId}
            label="Relay device"
          />
        );
      })}
      <SettingRow
        control={null}
        hint={
          <>
            <span style={hintLineStyle}>
              {deviceCountWords(account.devices.length, account.deviceLimit)}
            </span>
            {limitNotes.map((note) => (
              <span key={note} style={hintLineStyle}>
                {note}
              </span>
            ))}
          </>
        }
        label="Devices on the relay account"
      />
      {removing ? (
        <ConfirmDialog
          body={`${removing.name} stops using our relay within about a minute. It stays paired: same Wi-Fi and Tailscale links keep working until you unpair it.`}
          confirmLabel="Remove"
          label="Cancel removing the relay device"
          onCancel={() => setRemoving(null)}
          onConfirm={() => {
            removeDevice(removing.deviceId).catch(() => undefined);
            setRemoving(null);
          }}
          title={`Remove ${removing.name} from our relay?`}
        />
      ) : null}
    </>
  );
}

/** What the relay's switch does as it stands. On without a subscription in
 * order, it is not claimed to work: the subscription's row says why. */
function switchHint(on: boolean, account: RelayAccount | null): string {
  if (!on) {
    return "Off: devices reach this computer directly only.";
  }
  return account === null || paid(account)
    ? "On: devices that can't reach this computer directly go through our relay."
    : "On, but it can't be used until the subscription below is in order.";
}

/** Signed in: the switch, the subscription and the devices. */
function SignedInBlock({ on }: { on: boolean }) {
  const account = useRelay((state) => state.account);
  const { openSubscriptions, setOn, signOut } = useRelay.getState();
  useRecheckAfterSubscribing();
  // Signed in but not paid: subscribing is the one thing left to do.
  const unpaid = account !== null && !on && !paid(account);
  return (
    <>
      {unpaid ? (
        <div style={blockStyle}>
          <span style={rowHintStyle}>{subscriptionLine(account)}</span>
          <span style={rowHintStyle}>
            {turnsOnOncePaid(account)
              ? "Kriyon turns the relay on as soon as your subscription starts."
              : "Once it is paid, turn the relay on with its switch."}
          </span>
          <div style={actionsStyle}>
            <button
              className="kr-hover-accent"
              onClick={() => {
                openSubscriptions().catch(() => undefined);
              }}
              style={button("primary")}
              type="button"
            >
              {subscribeLabel(account)}
            </button>
          </div>
        </div>
      ) : null}
      <SettingRow
        control={
          <Switch
            ariaLabel="Our relay"
            checked={on}
            onChange={(next) => {
              setOn(next).catch(() => undefined);
            }}
          />
        }
        hint={switchHint(on, account)}
        label="Our relay"
      />
      <SettingRow
        control={
          <div style={actionsStyle}>
            {unpaid ? null : (
              <button
                className="kr-hover-surface"
                onClick={() => {
                  openSubscriptions().catch(() => undefined);
                }}
                style={button("secondary", "sm")}
                type="button"
              >
                {subscribeLabel(account)}
              </button>
            )}
            <button
              className="kr-hover-surface"
              onClick={() => {
                signOut().catch(() => undefined);
              }}
              style={button("ghost", "sm")}
              type="button"
            >
              Sign out
            </button>
          </div>
        }
        hint={
          <>
            {account ? subscriptionLine(account) : "Reading the subscription…"}{" "}
            {SAME_ACCOUNT_NOTE}
          </>
        }
        label="Subscription"
      />
      <RelayDevices />
    </>
  );
}

export function RelaySection() {
  const view = useRelay((state) => state.view);
  const error = useRelay((state) => state.error);
  useEffect(() => {
    const { load } = useRelay.getState();
    load().catch(() => undefined);
    const unlisten = onRelayChanged(() => {
      load().catch(() => undefined);
    });
    return () => {
      unlisten.then((stop) => stop()).catch(() => undefined);
    };
  }, []);
  if (!view?.available) {
    return null;
  }
  // Both: the last command's error, and what Rust reports now.
  const problems = [error, view.problem].filter(
    (line, index, all): line is string =>
      line !== null && all.indexOf(line) === index
  );
  return (
    <SettingGroup label="Our relay (paid)">
      {view.signedIn ? <SignedInBlock on={view.on} /> : <SignInBlock />}
      {problems.map((line) => (
        <span key={line} style={errorTextStyle}>
          {line}
        </span>
      ))}
    </SettingGroup>
  );
}
