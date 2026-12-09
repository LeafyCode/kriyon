/**
 * Settings › Appearance: Match phone (Steel, light or dark as the phone
 * is set), or any of the desktop's themes. Each choice is a small picture
 * of the phone in that theme: its background, a card, a line of text and
 * its accent, so the person sees it before choosing.
 */
import { useState } from "react";
import { Pressable, Text, View } from "react-native";
import { Icon, useLook } from "../kit.tsx";
import { usePhone } from "../state/phone.ts";
import { wordsOf } from "../state/words.ts";
import {
  fonts,
  LOOKS,
  type LookChoice,
  lookFor,
  type Tokens,
} from "../theme.ts";

/** A tiny phone screen in `t`: a card with a line, and an accent button. */
function Picture({ t }: { t: Tokens }) {
  return (
    <View style={{ backgroundColor: t.bg, flex: 1, gap: 6, padding: 8 }}>
      <View
        style={{
          backgroundColor: t.card,
          borderColor: t.lineSoft,
          borderRadius: 6,
          borderWidth: 1,
          gap: 4,
          padding: 6,
        }}
      >
        <View
          style={{
            backgroundColor: t.ink1,
            borderRadius: 2,
            height: 4,
            width: "70%",
          }}
        />
        <View
          style={{
            backgroundColor: t.muted,
            borderRadius: 2,
            height: 4,
            width: "45%",
          }}
        />
      </View>
      <View style={{ flexDirection: "row", gap: 4 }}>
        <View
          style={{
            backgroundColor: t.accent,
            borderRadius: 5,
            height: 10,
            width: 28,
          }}
        />
        <View
          style={{
            backgroundColor: t.amberFill,
            borderRadius: 5,
            height: 10,
            width: 10,
          }}
        />
      </View>
    </View>
  );
}

function Choice({
  choice,
  on,
  onPress,
}: {
  choice: LookChoice;
  on: boolean;
  onPress: () => void;
}) {
  const { t, text } = useLook();
  return (
    <Pressable
      accessibilityLabel={choice.label}
      accessibilityRole="radio"
      accessibilityState={{ checked: on }}
      onPress={onPress}
      style={({ pressed }) => ({
        backgroundColor: t.card,
        borderColor: on ? t.accentBright : t.lineSoft,
        borderRadius: 14,
        borderWidth: on ? 2 : 1,
        opacity: pressed ? 0.8 : 1,
        overflow: "hidden",
        width: "48%",
      })}
    >
      <View style={{ flexDirection: "row", height: 64 }}>
        {choice.id === null ? (
          <>
            <Picture t={lookFor(null, "dark").tokens} />
            <Picture t={lookFor(null, "light").tokens} />
          </>
        ) : (
          <Picture t={lookFor(choice.id, "dark").tokens} />
        )}
      </View>
      <View
        style={{
          alignItems: "center",
          flexDirection: "row",
          gap: 6,
          minHeight: 40,
          paddingHorizontal: 10,
        }}
      >
        <Text
          numberOfLines={1}
          style={[
            text.small,
            {
              color: on ? t.ink : t.ink2,
              flex: 1,
              fontFamily: on ? fonts.medium : fonts.regular,
              fontSize: 13,
            },
          ]}
        >
          {choice.label}
        </Text>
        {on ? <Icon color={t.accentInk} name="check" size={16} /> : null}
      </View>
    </Pressable>
  );
}

export function AppearanceSection() {
  const { t, text } = useLook();
  const look = usePhone((state) => state.look);
  const { setLook } = usePhone.getState();
  // Why the last pick wasn't kept, in the store's own words.
  const [problem, setProblem] = useState<string | null>(null);
  return (
    <View style={{ gap: 8 }}>
      <Text
        accessibilityRole="header"
        style={[text.label, { paddingHorizontal: 4 }]}
      >
        Appearance
      </Text>
      <View
        accessibilityLabel="Theme"
        accessibilityRole="radiogroup"
        style={{
          flexDirection: "row",
          flexWrap: "wrap",
          justifyContent: "space-between",
          rowGap: 10,
        }}
      >
        {LOOKS.map((choice) => (
          <Choice
            choice={choice}
            key={choice.id ?? "phone"}
            on={choice.id === look}
            onPress={() => {
              setProblem(null);
              setLook(choice.id).catch((error: unknown) =>
                setProblem(wordsOf(error))
              );
            }}
          />
        ))}
      </View>
      {problem ? (
        <Text
          accessibilityRole="alert"
          style={[text.caption, { color: t.red, paddingHorizontal: 4 }]}
        >
          {problem}
        </Text>
      ) : null}
      <Text style={[text.caption, { paddingHorizontal: 4 }]}>
        The same themes as Kriyon on your computer. Match phone follows the
        phone's light or dark setting.
      </Text>
    </View>
  );
}
