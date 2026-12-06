/**
 * Settings: alerts, the phone's theme, our relay (in a build that has one),
 * and this phone's key as computers show it. Computers, and forgetting
 * one, are on the Computers tab.
 */
import { Linking, ScrollView, Switch, Text, View } from "react-native";
import { Button, Pill, TabBar, useLargeText, useLook } from "../kit.tsx";
import { shortKey } from "../state/home.ts";
import { usePhone } from "../state/phone.ts";
import { alertsCanWork, alertsWord, pushLine } from "../state/push.ts";
import { fonts } from "../theme.ts";
import { AppearanceSection } from "./AppearanceSection.tsx";
import { RelaySection } from "./RelaySection.tsx";

export function SettingsScreen() {
  const { t, text } = useLook();
  const push = usePhone((state) => state.push);
  const deviceId = usePhone((state) => state.deviceId);
  const { show } = usePhone.getState();
  const alerts = alertsWord(push);
  const alertsOn = usePhone((state) => state.alertsOn);
  const alertsError = usePhone((state) => state.alertsError);
  const { setAlerts } = usePhone.getState();
  const large = useLargeText();
  const box = {
    backgroundColor: t.card,
    borderColor: t.line,
    borderRadius: 14,
    borderWidth: 1,
  };
  return (
    <View style={{ backgroundColor: t.bg, flex: 1 }}>
      <ScrollView
        contentContainerStyle={{
          gap: 22,
          paddingBottom: 32,
          paddingHorizontal: 16,
          paddingTop: 12,
        }}
        style={{ flex: 1 }}
      >
        <Text
          accessibilityRole="header"
          style={[text.h1, { paddingHorizontal: 4 }]}
        >
          Settings
        </Text>
        <View style={{ gap: 8 }}>
          <Text
            accessibilityRole="header"
            style={[text.label, { paddingHorizontal: 4 }]}
          >
            Alerts
          </Text>
          <View
            style={[
              box,
              {
                // Large text: the words get the width, the pill goes beneath.
                flexDirection: large ? "column" : "row",
                gap: 12,
                paddingHorizontal: 16,
                paddingVertical: 12,
              },
            ]}
          >
            <View style={{ flex: large ? undefined : 1, gap: 2 }}>
              <Text style={text.body}>When a session needs you</Text>
              <Text style={text.caption}>
                Says only "A session needs you". Details come from your
                computer.
              </Text>
              {alertsError ? (
                <Text style={[text.caption, { color: t.red }]}>
                  {alertsError}
                </Text>
              ) : null}
              {push && pushLine(push) ? (
                <Text style={[text.caption, { color: t.ink2 }]}>
                  {pushLine(push)}
                </Text>
              ) : null}
              {push === "not allowed" ? (
                <Button
                  kind="ghost"
                  label="Open phone settings"
                  onPress={() => {
                    Linking.openSettings().catch(() => undefined);
                  }}
                />
              ) : null}
            </View>
            <View
              style={{
                alignItems: large ? "flex-start" : "flex-end",
                gap: 8,
              }}
            >
              {alertsCanWork(push) ? (
                <Switch
                  accessibilityLabel="Alerts"
                  onValueChange={(on) => {
                    setAlerts(on).catch(() => undefined);
                  }}
                  // A thumb that shows on its track in both modes.
                  thumbColor={alertsOn ? t.onAccent : t.ink2}
                  trackColor={{ false: t.lineStrong, true: t.accent }}
                  value={alertsOn}
                />
              ) : null}
              <Pill
                align={large ? "flex-start" : "center"}
                label={alerts.label}
                tone={alerts.tone}
              />
            </View>
          </View>
        </View>

        <AppearanceSection />

        <RelaySection />

        {deviceId ? (
          <View style={{ gap: 8 }}>
            <Text
              accessibilityRole="header"
              style={[text.label, { paddingHorizontal: 4 }]}
            >
              This phone
            </Text>
            <View
              style={[
                box,
                {
                  alignItems: "center",
                  columnGap: 12,
                  flexDirection: "row",
                  flexWrap: "wrap",
                  justifyContent: "space-between",
                  minHeight: 48,
                  paddingHorizontal: 16,
                  paddingVertical: 10,
                },
              ]}
            >
              <Text style={[text.body, { color: t.ink2 }]}>Device key</Text>
              <Text
                accessibilityLabel={`Device key ${shortKey(deviceId).replaceAll("·", " ")}`}
                style={{ color: t.ink1, fontFamily: fonts.mono, fontSize: 13 }}
              >
                {shortKey(deviceId)}
              </Text>
            </View>
          </View>
        ) : null}
      </ScrollView>
      <TabBar current="settings" onChange={(tab) => show({ kind: tab })} />
    </View>
  );
}
