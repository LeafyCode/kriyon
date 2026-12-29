/**
 * Our relay, under Settings' "Reach from anywhere", only in a build that
 * has one: sign in (the same account as the computer's), the switch, and
 * the subscription's state. No buy button: subscriptions are managed on the
 * computer.
 */
import { useEffect } from "react";
import { Switch, Text, View } from "react-native";
import {
  deviceCountWords,
  deviceLimitNotes,
  sameNameNote,
  subscriptionWords,
} from "../../../../src/remote/relayWords.ts";
import { Button, useLook } from "../kit.tsx";
import { usePhone } from "../state/phone.ts";
import { useRelay } from "../state/relay.ts";
import { fonts } from "../theme.ts";

export function RelaySection() {
  const { t, text } = useLook();
  const view = useRelay((state) => state.view);
  const account = useRelay((state) => state.account);
  const error = useRelay((state) => state.error);
  const through = useRelay((state) => state.through);
  useEffect(() => {
    useRelay
      .getState()
      .load()
      .catch(() => undefined);
  }, []);
  if (!view?.available) {
    return null;
  }
  const { cancelSignIn, openSignInPage, setOn, signOut } = useRelay.getState();
  const problems = [error, view.problem].filter(
    (line, index, all): line is string =>
      line !== null && all.indexOf(line) === index
  );
  const row = {
    alignItems: "center" as const,
    borderBottomColor: t.lineSoft,
    borderBottomWidth: 1,
    flexDirection: "row" as const,
    gap: 12,
    minHeight: 48,
    paddingHorizontal: 16,
    paddingVertical: 12,
  };
  return (
    <View style={{ gap: 8 }}>
      <Text
        accessibilityRole="header"
        style={[text.label, { paddingHorizontal: 4 }]}
      >
        Reach from anywhere
      </Text>
      <View
        style={{
          backgroundColor: t.card,
          borderColor: t.line,
          borderRadius: 14,
          borderWidth: 1,
        }}
      >
        {view.signedIn ? (
          <>
            <View style={row}>
              <View style={{ flex: 1, gap: 2 }}>
                <Text style={text.body}>Our relay</Text>
                <Text style={text.caption}>
                  Traffic passes a server that can't read it.
                </Text>
              </View>
              <Switch
                accessibilityLabel="Our relay"
                onValueChange={(on) => {
                  setOn(on).catch(() => undefined);
                }}
                thumbColor={t.knob}
                trackColor={{ false: t.lineStrong, true: t.accent }}
                value={view.on}
              />
            </View>
            <View style={row}>
              {/* The label keeps its own width and the line takes the
                  rest: with `flex: 1` on the label, a long line squeezed it
                  to nothing and it wrapped one letter per line (Android). */}
              <Text style={[text.body, { color: t.ink2, flexShrink: 0 }]}>
                Subscription
              </Text>
              <Text style={[text.body, { flex: 1, textAlign: "right" }]}>
                {account
                  ? subscriptionWords(account)
                  : "Reading the subscription…"}
              </Text>
            </View>
            <View
              style={{ gap: 10, paddingHorizontal: 16, paddingVertical: 12 }}
            >
              <Text style={text.caption}>
                Subscriptions are managed on your computer. Sign in with the
                same account there.
              </Text>
              <AccountDevices />
              <AccountComputers />
              <Button
                kind="ghost"
                label="Sign out"
                onPress={() => {
                  signOut().catch(() => undefined);
                }}
              />
            </View>
          </>
        ) : (
          <View style={{ gap: 10, paddingHorizontal: 16, paddingVertical: 12 }}>
            <Text style={text.body}>Our relay</Text>
            <Text style={text.caption}>
              When no direct path works, this phone can reach your computer
              through our relay. Sign in with the same account on your computer.
            </Text>
            {view.signIn && !through ? (
              <View style={{ gap: 8 }}>
                <Text style={text.caption}>
                  Check the browser shows this code, then approve:
                </Text>
                <Text
                  accessibilityLabel={`Code ${view.signIn.userCode.split("").join(" ")}`}
                  style={{
                    color: t.ink,
                    fontFamily: fonts.mono,
                    fontSize: 22,
                    letterSpacing: 4,
                  }}
                >
                  {view.signIn.userCode}
                </Text>
                <View
                  style={{ flexDirection: "row", flexWrap: "wrap", gap: 8 }}
                >
                  <Button
                    kind="ghost"
                    label="Open the page again"
                    onPress={() => {
                      openSignInPage().catch(() => undefined);
                    }}
                  />
                  <Button
                    kind="ghost"
                    label="Cancel"
                    onPress={() => {
                      cancelSignIn().catch(() => undefined);
                    }}
                  />
                </View>
              </View>
            ) : (
              <SignInChoices />
            )}
          </View>
        )}
      </View>
      <Text style={[text.caption, { paddingHorizontal: 4 }]}>
        Free without it: the same Wi-Fi, or your own Tailscale.
      </Text>
      {problems.map((line) => (
        <Text
          key={line}
          style={[text.caption, { color: t.red, paddingHorizontal: 4 }]}
        >
          {line}
        </Text>
      ))}
    </View>
  );
}

/** A paired computer this phone controls, connected now: it can sign the
 * phone in (ADR-0067). `prefer` is the one to ask if it can: the phone ends
 * up on the account of the computer it asks, and our relay joins only
 * devices of one account. Next comes one that is on a relay: one that
 * isn't has no account to sign the phone in with. */
function useSigningComputer(
  prefer?: string
): { hostId: string; name: string } | null {
  // Plain values out of the store: an object made here would be new on
  // every read and render forever.
  const hostId = usePhone((state) => {
    const able = state.hosts.filter(
      (one) =>
        state.states[one.hostId]?.link === "connected" &&
        state.states[one.hostId]?.role === "controller"
    );
    const chosen =
      able.find((one) => one.hostId === prefer) ??
      able.find((one) => one.relayUrl) ??
      able[0];
    return chosen?.hostId ?? null;
  });
  const name = usePhone(
    (state) => state.hosts.find((one) => one.hostId === hostId)?.name ?? null
  );
  return hostId && name ? { hostId, name } : null;
}

/** Signed out: sign in through a connected computer (one tap there), or in
 * the browser. */
function SignInChoices({ prefer }: { prefer?: string }) {
  const computer = useSigningComputer(prefer);
  const through = useRelay((state) => state.through);
  const { signIn, signInThrough } = useRelay.getState();
  const browser = (
    <Button
      kind={computer ? "ghost" : "soft"}
      label={computer ? "Use the browser instead" : "Sign in"}
      onPress={() => {
        signIn().catch(() => undefined);
      }}
    />
  );
  if (!computer) {
    return browser;
  }
  if (through) {
    return <AskedComputer name={through} />;
  }
  return (
    <View style={{ gap: 8 }}>
      <Button
        kind="primary"
        label={`Sign in with ${computer.name}`}
        onPress={() => {
          signInThrough(computer.hostId, computer.name).catch(() => undefined);
        }}
      />
      {browser}
    </View>
  );
}

/** After pairing: a signed-out phone is offered our relay through the
 * computer it just paired with (`hostId`). Nothing otherwise. */
export function RelayOffer({ hostId }: { hostId: string }) {
  const { text } = useLook();
  const view = useRelay((state) => state.view);
  const error = useRelay((state) => state.error);
  useEffect(() => {
    useRelay
      .getState()
      .load()
      .catch(() => undefined);
  }, []);
  if (!view?.available || view.signedIn || view.signIn) {
    return null;
  }
  return (
    <View style={{ alignSelf: "stretch", gap: 8 }}>
      <Text style={[text.caption, { textAlign: "center" }]}>
        Reach it from anywhere: sign this phone in to our relay with the same
        account.
      </Text>
      <SignInChoices prefer={hostId} />
      {error ? <Text style={text.caption}>{error}</Text> : null}
    </View>
  );
}

/** How many of the package's devices the relay account uses, and what stops a
 * new one: the package's limit, and the day's limit on new devices, each in
 * its own words (the relay contract). */
function AccountDevices() {
  const { text } = useLook();
  const account = useRelay((state) => state.account);
  if (!account) {
    return null;
  }
  const used = account.devices.length;
  return (
    <View style={{ gap: 4 }}>
      <Text style={text.caption}>
        {deviceCountWords(used, account.deviceLimit)}
      </Text>
      {deviceLimitNotes({
        deviceLimit: account.deviceLimit,
        newDeviceLimitReached: account.newDeviceLimitReached,
        used,
      }).map((note) => (
        <Text key={note} style={text.caption}>
          {note}
        </Text>
      ))}
    </View>
  );
}

/** Platforms a computer runs on: those can be paired with (phones can't). */
const COMPUTERS = new Set(["macos", "windows", "linux"]);

/** Computers on the relay account not paired here yet: pair one with no QR
 * code; the person types the code on that computer (ADR-0067). */
function AccountComputers() {
  const { text } = useLook();
  const account = useRelay((state) => state.account);
  const paired = usePhone((state) => state.hosts);
  const { pairByAccount } = usePhone.getState();
  const unpaired = (account?.devices ?? []).filter(
    (device) =>
      COMPUTERS.has(device.platform) &&
      !paired.some((host) => host.hostId === device.deviceKey)
  );
  if (unpaired.length === 0) {
    return null;
  }
  // Two of one name (an old install on the same computer) say when each
  // last used the relay, so the right one is picked.
  const now = Date.now();
  return (
    <View style={{ gap: 8 }}>
      <Text style={text.caption}>
        On your relay account, not paired with this phone yet:
      </Text>
      {unpaired.map((computer) => (
        <Button
          key={computer.deviceId}
          kind="soft"
          label={[
            `Pair with ${computer.name}`,
            sameNameNote(computer, unpaired, now),
          ]
            .filter(Boolean)
            .join(", ")}
          onPress={() => {
            pairByAccount(computer.deviceKey).catch(() => undefined);
          }}
        />
      ))}
    </View>
  );
}

/** Waiting for the computer's yes: the code it asks the person to check. */
function AskedComputer({ name }: { name: string }) {
  const { t, text } = useLook();
  const code = useRelay((state) => state.view?.signIn?.userCode ?? null);
  if (!code) {
    return (
      <Text style={text.caption}>Say yes on {name} to sign this phone in.</Text>
    );
  }
  return (
    <View style={{ gap: 6 }}>
      <Text style={text.caption}>
        Say yes on {name}. Check it shows this code:
      </Text>
      <Text
        accessibilityLabel={`Code ${code.split("").join(" ")}`}
        style={{
          color: t.ink,
          fontFamily: fonts.mono,
          fontSize: 22,
          letterSpacing: 4,
        }}
      >
        {code}
      </Text>
    </View>
  );
}
