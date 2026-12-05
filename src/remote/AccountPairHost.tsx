/**
 * Account pairing on the host (ADR-0067): a device on this computer's relay
 * account asks to pair, with no QR code on screen. Kriyon asks the person
 * wherever they are, and they type the code their own device shows. A QR
 * pairing's code is asked in Settings instead.
 */
import { useEffect } from "react";
import { onRemoteCodeWanted } from "../ipc/bridge.ts";
import { CodeEntry } from "../settings/RemoteSection.tsx";
import { rowHintStyle } from "../settings/SettingParts.tsx";
import { useRemote } from "../state/remote.ts";
import { button } from "../theme/recipes.ts";
import { DialogPanel } from "../ui/ConfirmDialog.tsx";

export function AccountPairHost() {
  const pairing = useRemote((state) => state.status?.pairing ?? null);
  useEffect(() => {
    const { refresh } = useRemote.getState();
    refresh().catch(() => undefined);
    const unlisten = onRemoteCodeWanted(() => {
      refresh().catch(() => undefined);
    });
    return () => {
      unlisten.then((stop) => stop()).catch(() => undefined);
    };
  }, []);
  if (pairing?.state !== "codeWanted" || !pairing.byAccount) {
    return null;
  }
  const { stopPairing } = useRemote.getState();
  const turnDown = () => {
    stopPairing().catch(() => undefined);
  };
  return (
    <DialogPanel
      actions={
        <button
          className="kr-hover-surface"
          onClick={turnDown}
          style={button("ghost")}
          type="button"
        >
          Not mine
        </button>
      }
      label="Turn down the pairing"
      onClose={turnDown}
      title={`${pairing.deviceName} asks to pair with this computer`}
    >
      <span style={rowHintStyle}>
        It is signed in to your relay account. Paired, it can see and type in
        your sessions, as you can here. If it isn't yours, choose Not mine.
      </span>
      <CodeEntry
        deviceName={pairing.deviceName}
        expiresAtMs={pairing.expiresAtMs}
      />
    </DialogPanel>
  );
}
