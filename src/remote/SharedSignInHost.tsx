/**
 * Shared sign-in on the host (ADR-0067): a paired device asks to be signed in
 * to our relay with this computer's account. The person checks the device
 * shows the same code and says yes or no; Rust approves the code.
 */
import { type CSSProperties, useEffect, useState } from "react";
import {
  onRelaySignInAsk,
  type RelaySignInAsk,
  relayAnswerSignInAsk,
  relaySignInAskWaiting,
} from "../ipc/bridge.ts";
import { failureMessage } from "../ipc/failures.ts";
import { button } from "../theme/recipes.ts";
import { tokens } from "../theme/tokens.ts";
import { DialogPanel, dialogBodyStyle } from "../ui/ConfirmDialog.tsx";
import { showToast } from "../ui/Toast.tsx";

const codeStyle: CSSProperties = {
  color: tokens.color.ink.bright,
  fontFamily: tokens.font.mono,
  fontSize: "18px",
  letterSpacing: "0.15em",
};

/**
 * How long "Sign in" waits after a newer ask took the place of the one
 * showing: a click already on its way was meant for the code before.
 */
const READ_AGAIN_MS = 1000;

export function SharedSignInHost() {
  const [ask, setAsk] = useState<RelaySignInAsk | null>(null);
  // The code a newer ask replaced on screen, until the person had time to
  // read the new one.
  const [replaced, setReplaced] = useState<string | null>(null);
  useEffect(() => {
    relaySignInAskWaiting()
      .then((waiting) => {
        if (waiting) {
          setAsk(waiting);
        }
      })
      .catch(() => undefined);
    const unlisten = onRelaySignInAsk((next) => {
      setAsk((showing) => {
        if (showing && showing.userCode !== next.userCode) {
          setReplaced(showing.userCode);
        }
        return next;
      });
    });
    return () => {
      unlisten.then((stop) => stop()).catch(() => undefined);
    };
  }, []);
  useEffect(() => {
    if (replaced === null) {
      return;
    }
    const timer = setTimeout(() => setReplaced(null), READ_AGAIN_MS);
    return () => clearTimeout(timer);
  }, [replaced]);
  if (!ask) {
    return null;
  }
  const answer = (yes: boolean) => {
    setAsk(null);
    relayAnswerSignInAsk(ask.userCode, yes)
      .then((words) => showToast(words))
      .catch((error: unknown) => showToast(failureMessage(error), "error"));
  };
  return (
    <DialogPanel
      actions={
        <>
          <button
            className="kr-hover-surface"
            onClick={() => answer(false)}
            style={button("secondary")}
            type="button"
          >
            Not now
          </button>
          <button
            className="kr-hover-accent"
            disabled={replaced !== null}
            onClick={() => answer(true)}
            style={button("primary")}
            type="button"
          >
            Sign in
          </button>
        </>
      }
      label="Don't sign the device in"
      onClose={() => answer(false)}
      title={`Sign ${ask.deviceName} in to our relay?`}
    >
      <p style={dialogBodyStyle}>
        It uses this computer's relay account, so it can reach this computer
        from anywhere. Check {ask.deviceName} shows this code:
      </p>
      <p style={codeStyle}>{ask.userCode}</p>
    </DialogPanel>
  );
}
